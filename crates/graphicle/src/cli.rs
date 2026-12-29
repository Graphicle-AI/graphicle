//! The `graphicle` command line, shared by every edition: a program's `main`
//! sets its allocator and calls [`main_with`] with its extensions (Core:
//! [`Extensions::none`]). Extensions add subcommands through
//! `Extension::cli` and run them through `Extension::run_cli`, which gets
//! the parsed command line of those subcommands before the core would.
use crate::{
    Error, Result,
    api::{self, App},
    extension::{CliContext, Extensions, ServeContext},
    jobs::Worker,
    local, model,
    store::{Store, s},
};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::IsTerminal,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};
use tokio::io::AsyncWriteExt;

fn bytes_per_token(s: &str) -> std::result::Result<f64, String> {
    let rate = s
        .parse::<f64>()
        .map_err(|_| "bytes_per_token must be a number from 1 to 16".to_string())?;
    if rate.is_finite() && (1.0..=16.0).contains(&rate) {
        Ok(rate)
    } else {
        Err("bytes_per_token must be a number from 1 to 16".to_string())
    }
}

pub(crate) fn prefix_share(s: &str) -> std::result::Result<f64, String> {
    let share = s
        .parse::<f64>()
        .map_err(|_| "prefix_share must be a number from 0.1 to 1".to_string())?;
    if share.is_finite() && (0.1..=1.0).contains(&share) {
        Ok(share)
    } else {
        Err("prefix_share must be a number from 0.1 to 1".to_string())
    }
}

pub(crate) fn positive_cost(s: &str) -> std::result::Result<f64, String> {
    let cost = s
        .parse::<f64>()
        .map_err(|_| "--max-cost must be a positive number of US dollars".to_string())?;
    if cost.is_finite() && cost > 0.0 {
        Ok(cost)
    } else {
        Err("--max-cost must be a positive number of US dollars".to_string())
    }
}

#[derive(Parser)]
#[command(
    name = "graphicle",
    version,
    about = crate::terminal::ABOUT,
    // `graphicle help [--all] [COMMAND]` is the core's own command.
    disable_help_subcommand = true
)]
struct Cli {
    /// The data folder (default: GRAPHICLE_DATA_DIR, else the platform's).
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// The model configuration (default: models.json in the data folder).
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Open the data folder read-only: queries answer, commands that would
    /// write are refused, and no file of the store changes (also
    /// GRAPHICLE_READ_ONLY=1).
    #[arg(long, global = true)]
    read_only: bool,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Set up this repository for you and your agents in one step.
    ///
    /// Syncs the folder and builds its code graph, connects the agent
    /// clients found on this machine to the one MCP server (the code graph,
    /// recall, and memory drafts for review; Claude Code gets its five
    /// essential tools), with session capture for Claude Code and Codex,
    /// adds a two-line Graphicle section to AGENTS.md (and CLAUDE.md when it
    /// exists) unless Claude Code is the only agent, and adds Git hooks that
    /// keep the project fresh. Every file it changes outside the data folder
    /// is listed, backed up once as <file>.graphicle-bak, and undone by
    /// `graphicle disconnect`. Running it again is safe.
    Setup {
        /// The folder to set up (default: this folder).
        path: Option<PathBuf>,
        /// Answer yes: connect every client found, create AGENTS.md when it
        /// is missing, and answer with a model found in this environment.
        #[arg(long, short = 'y')]
        yes: bool,
        /// The clients to connect: all, none, or a list such as
        /// claude-code,cursor (claude-code, codex, cursor, vscode, claude,
        /// muse, opencode).
        #[arg(long, value_name = "LIST")]
        clients: Option<String>,
        /// No session-capture hooks for Claude Code and Codex.
        #[arg(long)]
        no_capture: bool,
        /// No Git hooks.
        #[arg(long)]
        no_hooks: bool,
        /// No Graphicle section in AGENTS.md or CLAUDE.md.
        #[arg(long)]
        no_instructions: bool,
        /// Replace Graphify's MCP entries and its CLAUDE.md or AGENTS.md
        /// section with Graphicle's (asked on a terminal).
        #[arg(long)]
        switch_from_graphify: bool,
        /// Also give Claude Code guard hooks that point its searches and
        /// source reads here to the graph tools. Without it, setup removes
        /// the guard hooks an earlier setup installed.
        #[arg(long)]
        guards: bool,
        /// Also give Claude Code a prompt hook: before each prompt that is a
        /// code question, it adds `graphicle context`'s packet (at most 8,400
        /// characters); nothing for other or short prompts, or when it fails
        /// or takes over 10 seconds. Without it, setup leaves an earlier
        /// setup's prompt hook as it is (`graphicle disconnect` removes it).
        #[arg(long)]
        prompt_context: bool,
        /// The tools each client's entry publishes: all (every tool, as in
        /// 0.1.0), essentials (query_graph, get_node, get_neighbors,
        /// recall_project, read_project_source), graph or memory. Default:
        /// essentials for Claude Code, all for the other clients.
        #[arg(long, value_name = "SET", value_parser = ["all", "essentials", "graph", "memory"])]
        tools: Option<String>,
        /// Print the JSON report.
        #[arg(long)]
        json: bool,
    },
    /// Connect a coding client to this local project's MCP server: its
    /// sources, code graph and reviewed memory, in one server.
    ///
    /// The project is this folder's (or --project). Claude Code and VS Code
    /// get an entry in this folder that finds the project from the folder it
    /// starts in; Claude Desktop, Cursor, Codex, Muse Code and OpenCode get
    /// an entry named after the project (`graphicle-<name>`) that names it.
    /// Without a client, every client found on this machine is connected
    /// (asked on a terminal; --all does not ask) and set up for the code
    /// graph, as with --graph.
    Connect {
        /// claude-code, codex, cursor, vscode, claude (Claude Desktop), muse
        /// (Muse Code) or opencode (OpenCode).
        client: Option<String>,
        /// Connect every client found, without asking.
        #[arg(long, conflicts_with_all = ["client", "config_path", "name"])]
        all: bool,
        /// Print the JSON reply (the default when the output is not a
        /// terminal).
        #[arg(long)]
        json: bool,
        #[arg(long)]
        config_path: Option<PathBuf>,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The entry's name in the client's configuration.
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        replace: bool,
        /// Also install session-capture hooks (claude-code: this folder's
        /// .claude/settings.local.json; codex: the user's hooks.json;
        /// cursor: ~/.cursor/hooks.json, for every synced project; muse:
        /// Graphicle's Muse Code plugin, a preview, with the server, a skill
        /// and the hooks, through `muse plugins install`; setup leaves it to
        /// this flag). They import completed turns after each answer and add
        /// reviewed memory at session start; they never block the client.
        #[arg(long)]
        hooks: bool,
        /// Also give the client the work-state tools (`work_state_write`,
        /// `work_state_read`) for its own to-do lists. Open items appear,
        /// labelled unreviewed, in the session-start context. The tools that
        /// store and delete conversations come with them.
        #[arg(long)]
        work_state: bool,
        /// Set the agent up for the code graph as well, as setup does: an
        /// entry with every tool lets it propose memory drafts for review
        /// (as --allow-learning).
        #[arg(long)]
        graph: bool,
        /// Let the agent propose memory drafts, which a member reviews
        /// (`propose_memory` and the other learning tools).
        #[arg(long)]
        allow_learning: bool,
        /// Claude Code: guard hooks (this folder's
        /// .claude/settings.local.json) that point its searches and source
        /// reads in a synced folder to the graph and recall tools.
        #[arg(long)]
        guards: bool,
        /// The tools the entry publishes: all, essentials (query_graph,
        /// get_node, get_neighbors, recall_project, read_project_source),
        /// graph or memory. Default: essentials for Claude Code, all for the
        /// other clients.
        #[arg(long, value_name = "SET", value_parser = ["all", "essentials", "graph", "memory"])]
        tools: Option<String>,
    },
    /// Remove what Graphicle added for this folder's project: client
    /// entries, capture and guard hooks, the AGENTS.md and CLAUDE.md section
    /// and the Git-hook lines. A backup is put back when the file is then the
    /// same.
    Disconnect {
        /// Only this client's entry and hooks.
        client: Option<String>,
        /// Everything Graphicle added, for every project.
        #[arg(long, conflicts_with = "client")]
        all: bool,
        /// Print the JSON report.
        #[arg(long)]
        json: bool,
    },
    #[command(hide = true)]
    DocumentWorker { path: PathBuf },
    /// Create a workspace for a team server; its access keys are saved
    /// locally.
    ///
    /// To set up a repository on this computer, run `graphicle setup`
    /// instead: it creates the local workspace itself.
    Init {
        #[arg(long, default_value = "My workspace")]
        name: String,
    },
    /// Open the app in your browser, reusing a running Graphicle server.
    ///
    /// With PATH, sync that folder first. The address is printed when no
    /// browser can be started (an SSH session, no display, or
    /// GRAPHICLE_NO_BROWSER=1).
    #[command(visible_alias = "start")]
    Open {
        path: Option<PathBuf>,
        #[arg(long, default_value_t = 8854)]
        port: u16,
    },
    /// Run the native HTTP app and persistent workflow worker.
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        listen: IpAddr,
        #[arg(long, default_value_t = 8854)]
        port: u16,
        #[arg(long)]
        open: bool,
        /// Do not run the background workflow worker loop (also
        /// GRAPHICLE_NO_WORKER=1, or automatically under --read-only). Use on
        /// query-serving nodes of a shared PostgreSQL cluster when a dedicated
        /// worker runs elsewhere.
        #[arg(long)]
        no_worker: bool,
        #[arg(long)]
        mcp_learning: bool,
        /// Publish the work-state tools on the HTTP MCP endpoint.
        #[arg(long)]
        mcp_work_state: bool,
        /// The tools the HTTP MCP endpoint publishes: all, graph (every tool
        /// that reads the code graph: the graph engine's tools and resources
        /// and the graph-history tools), memory (the other tools; recall
        /// still reads the code graph unless --mcp-set graph_retrieval=false)
        /// or essentials (query_graph, get_node, get_neighbors,
        /// recall_project, read_project_source).
        #[arg(long, default_value = "all", value_parser = ["all", "essentials", "graph", "memory"])]
        mcp_tools: String,
        /// Fix a switch of recall_project on the HTTP MCP endpoint, for
        /// example graph_retrieval=false or scope=project: no request can
        /// change it, and every recall packet echoes it. Each switch at most
        /// once; an unknown switch is refused.
        #[arg(long = "mcp-set", value_name = "SWITCH=VALUE")]
        mcp_set: Vec<String>,
        /// HTTPS origin of a reverse proxy. Public workspace creation is disabled.
        #[arg(long)]
        public_origin: Option<String>,
        /// The background jobs this server runs itself: all, no-graph (all
        /// but project and link, which build and link code graphs) or none.
        /// `graphicle worker` runs the others [default: all, or
        /// GRAPHICLE_SERVE_JOBS].
        #[arg(long, value_enum, value_name = "WHICH", hide_possible_values = true)]
        jobs: Option<crate::serve_jobs::ServeJobs>,
    },
    /// Import or update a project, respecting .gitignore and source limits,
    /// then build its code graph, with a line of progress on standard error.
    Sync {
        /// The folder to sync (default: the project this folder is in, else
        /// this folder).
        path: Option<PathBuf>,
        /// The project to sync the folder into: an id, a key or another of
        /// its folders (default: the project of this folder, else a new one).
        #[arg(long)]
        project: Option<String>,
        /// Build the code graph in a background process and return at once.
        #[arg(long, conflicts_with = "no_graph")]
        background: bool,
        /// Leave the code graph to be built later: `graphicle mcp`, `serve`,
        /// `ask` and the next sync build it.
        #[arg(long)]
        no_graph: bool,
        /// Build this project's code graph, but leave the workspace-wide
        /// cross-repository link job queued for a worker (also
        /// GRAPHICLE_NO_LINK_DRAIN=1).
        #[arg(long, conflicts_with_all = ["no_graph", "background", "wait"])]
        no_link: bool,
        /// Return only when the code graph is built and the workspace's
        /// imports are linked with it, here or by another process; fail when
        /// either fails.
        #[arg(long, conflicts_with_all = ["background", "no_graph", "quiet"])]
        wait: bool,
        /// Print JSON (the default when the output is not a terminal).
        #[arg(long)]
        json: bool,
        /// Print nothing on success, and do nothing when the folder has not
        /// changed since its last sync (what the git hooks run).
        #[arg(long, conflicts_with = "json")]
        quiet: bool,
    },
    /// Build a project's code graph (the process `sync --background` starts).
    #[command(hide = true)]
    BuildGraph {
        #[arg(long)]
        project: String,
    },
    /// Attach a local workspace using a credential from the environment.
    Login {
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        key_env: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// Replace this workspace's owner key; the old one stops working.
    ///
    /// Do this when somebody else may have read the key. It is saved in the
    /// data folder, as `init` saves it. Running Graphicle programs and agents
    /// go on after a restart; whatever used the old key over HTTP needs the
    /// new one. Members' keys stay as they are.
    RenewKey,
    /// Show this project's sync, code graph, agents, hooks and model.
    Status {
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// Print the project's status as JSON (the default when the output
        /// is not a terminal).
        #[arg(long)]
        json: bool,
    },
    /// Check the installation, this project and its agents; print the
    /// command that fixes each problem.
    Doctor {
        /// Apply the safe fixes: re-sync this project (which rebuilds its
        /// code graph) and rewrite agent entries whose program is missing.
        #[arg(long)]
        fix: bool,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The app's port to check.
        #[arg(long, default_value_t = 8854)]
        port: u16,
        /// Print JSON (the default when the output is not a terminal).
        #[arg(long)]
        json: bool,
    },
    /// Retrieve evidence without calling a model.
    Context {
        /// The question; `-` reads it from standard input (at most 1 MiB).
        question: String,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// Search every project of the workspace you can read (at most 8):
        /// this folder's project (or --project) first, then the others.
        #[arg(long)]
        workspace: bool,
        /// The packet's budget in tokens [default: 3000].
        #[arg(long)]
        max_tokens: Option<usize>,
        /// Most characters of the packet. Without it, 4 per token of
        /// --max-tokens when that is given, else 8,400, which keeps a prompt
        /// hook that prints the packet below the 10,000 characters Claude
        /// Code shows in full.
        #[arg(long)]
        max_chars: Option<usize>,
        /// Order notes and documents first for a question in prose, quote one
        /// window per file and date each excerpt (the packet's notes_first
        /// says what applied).
        #[arg(long)]
        notes_first: bool,
        /// Answer a question that is an identifier, or only asks where named
        /// identifiers are defined or used, with the full retrieval instead
        /// of their definitions and references from the code graph (the
        /// packet's route says which path ran).
        #[arg(long)]
        no_identifier_route: bool,
        /// Rank source files ahead of documentation, tests and vendored code:
        /// auto (for a code question, the default), true or false.
        #[arg(long, value_name = "WHEN", value_parser = ["auto", "true", "false"])]
        code_first: Option<String>,
        /// Search a code question by its content, not its instructions:
        /// auto (the default), true or false.
        #[arg(long, value_name = "WHEN", value_parser = ["auto", "true", "false"])]
        query_focus: Option<String>,
        /// Rank the files that hold or define the identifiers and paths the
        /// question names: auto (for a code question, the default), true or
        /// false.
        #[arg(long, value_name = "WHEN", value_parser = ["auto", "true", "false"])]
        identifier_arm: Option<String>,
        /// After the excerpts, list the paths of this many next-ranked files
        /// (0 to 40; default 10 for a code question, 0 otherwise).
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(0..=40))]
        more_files: Option<u64>,
        /// Configured local ONNX embedding profile; requires a prepared vector index.
        #[arg(long)]
        local_embedding_profile: Option<String>,
        /// Configured local ONNX cross-encoder; reranks at most 32 fused sources.
        /// Not a default: on one conversation's history it did not raise
        /// held-out recall.
        #[arg(long)]
        local_reranker_profile: Option<String>,
        /// Print the packet as JSON (the default when the output is not a
        /// terminal).
        #[arg(long)]
        json: bool,
        /// The prompt hook's quick packet while the passage index is not
        /// ready: the files that define the code names the question gives.
        #[arg(long, hide = true)]
        graph_only: bool,
    },
    /// Pack the project's code for a question into one prompt, to a token
    /// budget: architecture, focus code, call paths, tests, docs and more of
    /// the repository, with a manifest. Without a question, an overview.
    Pack {
        /// The question; `-` reads it from standard input (at most 1 MiB).
        question: Option<String>,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The pack's budget in tokens, a hard limit [default: 128000].
        #[arg(long, value_name = "TOKENS", value_parser = clap::value_parser!(u64).range(512..=2_000_000))]
        budget: Option<u64>,
        /// markdown (the default), xml, or json (the pack's chunks, with
        /// their markdown text, and the manifest).
        #[arg(long, default_value = "markdown", value_parser = ["markdown", "xml", "json"])]
        format: String,
        /// Count tokens exactly with this Hugging Face tokenizer.json; without
        /// it, an estimate with a margin.
        #[arg(long, value_name = "PATH")]
        tokenizer: Option<PathBuf>,
        /// Estimate tokens as UTF-8 bytes divided by this number, for all
        /// text alike and without a margin (to match another tool's sizing),
        /// instead of the per-language estimate.
        #[arg(long, value_name = "N", conflicts_with = "tokenizer", value_parser = bytes_per_token)]
        bytes_per_token: Option<f64>,
        /// relevant-last puts the most relevant code at the end, next to the
        /// question; relevant-first puts it first.
        #[arg(long, default_value = "relevant-last", value_parser = ["relevant-last", "relevant-first"])]
        order: String,
        /// Which chunks start each line with its number.
        #[arg(long, default_value = "focus", value_parser = ["focus", "all", "none"])]
        line_numbers: String,
        /// The sections, comma-separated: arch, map, focus, paths, tests,
        /// docs, breadth, manifest [default: all; map is the cache layout's].
        #[arg(long, value_name = "LIST")]
        sections: Option<String>,
        /// standard: one pack for the question. cache: a repository part
        /// that is the same for every question at this commit, budget and
        /// settings (a provider's prompt cache bills it at the cached price
        /// on follow-up questions), then a question part [default: standard;
        /// cache with --prefix-share].
        #[arg(long, value_parser = ["standard", "cache"])]
        layout: Option<String>,
        /// With the cache layout: the share of the budget the repository part
        /// takes at most, from 0.1 to 1; 1.0 is a stable pack, where only the
        /// question after it changes [default: 0.9].
        #[arg(long, value_name = "F", value_parser = prefix_share)]
        prefix_share: Option<f64>,
        /// Write the pack to this file instead of standard output.
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Answer from the project's original sources with the configured model.
    ///
    /// By default a `basic` job: one model call reads the retrieved excerpts
    /// under the grounded-v2 answer contract and cites exact quotes.
    Ask {
        question: String,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The answering workflow: `basic`, or `reflect`, whose model calls
        /// search and read further sources, then check the answer against
        /// them.
        #[arg(long, default_value = "basic", value_parser = ["basic", "reflect"])]
        workflow: String,
        /// Save the answer as a memory draft for review (`--workflow reflect`).
        #[arg(long)]
        retain: bool,
        /// Most model calls the job may make.
        #[arg(long, default_value_t = 4)]
        max_calls: usize,
        /// Answer in one model call from a pack of the project's code
        /// (`graphicle pack`) that fills the model's input limit, for a model
        /// with a long context window; each cited path:line is checked
        /// against the working tree.
        #[arg(long, conflicts_with_all = ["retain", "workflow"])]
        pack: bool,
        /// With --pack: the pack's budget in tokens [default: the model's
        /// input limit less room for the question].
        #[arg(long, value_name = "TOKENS", requires = "pack")]
        budget: Option<usize>,
        /// With --pack: the configured model profile to ask [default: the
        /// answer model].
        #[arg(long, value_name = "NAME", requires = "pack")]
        model: Option<String>,
        /// With --pack: the pack's layout, standard or cache (a repository
        /// part that a provider's prompt cache can bill at the cached price
        /// on follow-up questions, then a question part) [default: standard;
        /// cache with --prefix-share].
        #[arg(long, value_parser = ["standard", "cache"], requires = "pack")]
        layout: Option<String>,
        /// With --pack and the cache layout: the share of the budget the
        /// repository part takes at most, from 0.1 to 1 [default: 0.9].
        #[arg(long, value_name = "F", requires = "pack", value_parser = prefix_share)]
        prefix_share: Option<f64>,
        /// Print the job as JSON (the default when the output is not a
        /// terminal).
        #[arg(long)]
        json: bool,
    },
    /// Plan a change from a pack of the project's code: steps, files to edit
    /// with line ranges, new files, tests and risks, checked against the
    /// working tree. Nothing is changed.
    Plan {
        /// The change request; `-` reads it from standard input.
        request: String,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The pack's budget in tokens [default: the model's input limit less
        /// room for the request].
        #[arg(long, value_name = "TOKENS")]
        budget: Option<usize>,
        /// The configured model profile to ask [default: the answer model].
        #[arg(long, value_name = "NAME")]
        model: Option<String>,
        /// The pack's layout, standard or cache [default: standard; cache
        /// with --prefix-share].
        #[arg(long, value_parser = ["standard", "cache"])]
        layout: Option<String>,
        /// With the cache layout: the share of the budget the repository part
        /// takes at most, from 0.1 to 1 [default: 0.9].
        #[arg(long, value_name = "F", value_parser = prefix_share)]
        prefix_share: Option<f64>,
        /// Print the plan as JSON (the default when the output is not a
        /// terminal).
        #[arg(long)]
        json: bool,
    },
    /// Review a change: what the head adds since its merge base with the
    /// base, from a cache-aware pack whose change part holds the changed
    /// code, its callers and callees and its tests. Comments must sit on
    /// changed lines and cite evidence that holds in the working tree;
    /// --format github prints a review for GitHub. Nothing is posted.
    Review(crate::review::Args),
    /// A project wiki a model writes from the code, docs and reviewed
    /// memories: one cited article per area of the code and an index,
    /// rewritten only where the sources changed; and health checks of docs,
    /// memories and the wiki. Every model call is opt-in, capped by
    /// --max-cost and logged in the spend log.
    Wiki {
        #[command(subcommand)]
        action: crate::project_wiki::Action,
    },
    /// The spend log of `ask --pack`, `plan` and `fix`: calls, tokens, the
    /// cached share and the cost at the configured price, by day and model.
    /// The log is `usage.jsonl` in the data folder, one line per model call,
    /// without prompts or answers.
    Usage {
        /// Only calls since this day (2026-10-26, UTC) or time
        /// (2026-10-26T12:00:00Z).
        #[arg(long, value_name = "WHEN")]
        since: Option<String>,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Remove the reservations of calls not logged yet (each ends by
        /// itself when its call is logged, its process ends, or 40 minutes
        /// pass), for example after a crash; then print the report.
        #[arg(long)]
        clear_pending: bool,
    },
    /// Fix an issue on a new branch: a cache-aware pack focused on the issue,
    /// a plan, then edits as search-and-replace blocks, applied in a new git
    /// worktree from HEAD and tested with your test command; a failure goes
    /// back to the model, for at most --rounds rounds. Your working tree and
    /// branch are never touched, and nothing is pushed.
    Fix {
        /// The issue's text; `-` reads it from standard input.
        #[arg(conflicts_with = "issue_file")]
        issue: Option<String>,
        /// Read the issue's text from this file (at most 1 MiB).
        #[arg(long, value_name = "FILE")]
        issue_file: Option<PathBuf>,
        /// The test command, run with `sh -c` (`cmd /C` on Windows) in the
        /// new worktree; never a command the model suggests [default: the
        /// configuration's fix.test, else none, and the change is untested].
        #[arg(long, value_name = "CMD")]
        test: Option<String>,
        /// Rounds of edits and tests at most.
        #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=10))]
        rounds: u64,
        /// The pack's budget in tokens [default: the model's input limit less
        /// room for the issue].
        #[arg(long, value_name = "TOKENS")]
        budget: Option<usize>,
        /// The new branch [default: graphicle/fix-<words of the issue>].
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        /// Commit the changes on the new branch (else they stay in its
        /// worktree).
        #[arg(long)]
        commit: bool,
        /// Seconds the test command may run, 1 to 86400 [default: the
        /// configuration's fix.timeout_seconds, else 600].
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..=86_400))]
        timeout: Option<u64>,
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long)]
        project: Option<String>,
        /// The configured model profile to ask [default: the answer model].
        #[arg(long, value_name = "NAME")]
        model: Option<String>,
        /// The pack's layout, standard or cache [default: standard; cache
        /// with --prefix-share].
        #[arg(long, value_parser = ["standard", "cache"])]
        layout: Option<String>,
        /// With the cache layout: the share of the budget the repository part
        /// takes at most, from 0.1 to 1 [default: 0.9].
        #[arg(long, value_name = "F", value_parser = prefix_share)]
        prefix_share: Option<f64>,
        /// A passage the pack takes first, whatever the issue's words rank:
        /// PATH, PATH:LINE (the lines around it) or PATH:START-END, as the
        /// project shows the path (`graphicle pixel`'s candidates, for one).
        /// In the cache layout it leads the question part, which takes what
        /// the repository part leaves of --budget. Repeatable, at most 50.
        #[arg(long, value_name = "PATH[:LINES]")]
        focus: Vec<String>,
        /// Print the report as JSON (the default when the output is not a
        /// terminal).
        #[arg(long)]
        json: bool,
    },
    /// Point at a pixel of a screenshot and get the code that draws it:
    /// SAM 3.1 finds the element under the point, the model reads its
    /// strings, and Graphicle finds them in the project's code (string
    /// literals, localization calls, then the code graph), ranked as
    /// path:line. With --text, only the lookup runs: no model call.
    Pixel(crate::pixel::Args),
    /// Drive a web app with a model's computer use (Muse Wonder or Muse
    /// Spark 1.3 on the Meta Model API): the model sees screenshots and
    /// sends clicks and keys, which your driver runs in a browser, until the
    /// issue's bug shows (or, with --look-for expected, the expected
    /// behaviour). Saves each screenshot and a step log; every call goes in
    /// the spend log, under the profile's caps and --max-cost.
    See(crate::computer::Args),
    /// Build, update and query code graphs with the graph engine
    /// (`graphicle graph --help` lists its commands).
    ///
    /// Runs the graph engine, `graphicle-graph`, with the arguments after
    /// `graph` unchanged: `graphicle graph update .` is `graphicle-graph
    /// update .`, with the engine's own input, output and exit status.
    /// `graphicle graph` alone prints the engine's help. The engine is found
    /// next to this program, else on PATH.
    #[command(disable_help_flag = true)]
    Graph {
        /// The engine's command and options.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Queue extraction, embeddings or source sync.
    Run {
        kind: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        arguments: Option<PathBuf>,
        #[arg(long)]
        wait: bool,
        #[arg(long, default_value_t = 4)]
        max_calls: usize,
    },
    Jobs {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        job: Option<String>,
    },
    Worker {
        #[arg(long)]
        once: bool,
    },
    /// Run an inference consumer on another machine; canonical memory stays on the coordinator.
    RedisWorker {
        #[arg(long)]
        queue_config: PathBuf,
        #[arg(long)]
        model_profile: Option<String>,
        #[arg(long)]
        once: bool,
    },
    /// Serve a project over MCP on standard input and output: its sources,
    /// reviewed memory and code graph in one server (the graph engine's
    /// tools keep Graphify's names). No Python process is used.
    Mcp {
        /// The project: an id, a key or a synced folder (default: this
        /// folder's project, else the last synced one).
        #[arg(long, conflicts_with = "workspace")]
        project: Option<String>,
        /// Serve every project of the workspace you can read instead of one:
        /// `recall_project` searches them all unless its `repo` names one,
        /// and the other tools need `repo` (`list_projects` lists them).
        #[arg(long)]
        workspace: bool,
        /// With --project, serve the workspace as --workspace does when the
        /// project is not found, instead of failing: for a client that
        /// starts one server in every folder, such as Muse Code's plugin
        /// (`--project . --or-workspace`).
        #[arg(long, conflicts_with_all = ["workspace", "pull_requests"])]
        or_workspace: bool,
        #[arg(long)]
        allow_learning: bool,
        /// Publish `work_state_write` and `work_state_read`: the agent's own
        /// to-do lists, stored per project and shown at session start; and
        /// `store_conversation` and `delete_conversation`. Not
        /// with --workspace, which has no project to keep them in.
        #[arg(long, conflicts_with = "workspace")]
        work_state: bool,
        /// The tools to publish: all, graph (every tool that reads the code
        /// graph: the graph engine's tools and resources and the
        /// graph-history tools), memory (the other tools; recall still
        /// reads the code graph unless --set graph_retrieval=false) or
        /// essentials (query_graph, get_node, get_neighbors, recall_project
        /// and read_project_source, with short instructions on when to call
        /// them and when grep is enough: what setup gives Claude Code).
        #[arg(long, default_value = "all", value_parser = ["all", "essentials", "graph", "memory"])]
        tools: String,
        /// Fix a switch of recall_project for the session, for example
        /// graph_retrieval=false or scope=project: no request can change it,
        /// and every recall packet echoes it. Each switch at most once; an
        /// unknown switch is refused.
        #[arg(long = "set", value_name = "SWITCH=VALUE")]
        set: Vec<String>,
        /// Print this server's manifest as JSON and exit: the program's
        /// version, edition and sha256, the tools and instructions it would
        /// serve with their sha256, the switches it fixes, and the schema
        /// versions, for a record of exactly what a run used.
        #[arg(long)]
        manifest: bool,
        /// Also publish the graph engine's pull-request tools (list_prs,
        /// get_pr_impact, triage_prs), which run gh here: start the server in
        /// the project's own folder. Not with --workspace, which has no
        /// project folder.
        #[arg(long, conflicts_with = "workspace")]
        pull_requests: bool,
    },
    /// Show the work-state lists agents recorded for a project, the most
    /// recently written first.
    WorkState {
        #[arg(long)]
        project: Option<String>,
        /// Only this list.
        #[arg(long)]
        list: Option<String>,
        /// Also show items and lists marked done or dropped.
        #[arg(long)]
        include_closed: bool,
        /// Print the JSON reply instead of the text.
        #[arg(long)]
        json: bool,
    },
    /// Capture Claude Code, Codex or Muse Code sessions as project sources: completed
    /// turns with `<private>` spans dropped, credentials redacted and large
    /// tool output replaced by its size and digest. No model is called.
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
    /// Lifecycle-hook entry point (installed by `connect <client> --hooks`):
    /// reads the hook's JSON on stdin, never blocks the client, always exits 0.
    #[command(hide = true)]
    Hook {
        client: String,
        event: String,
        /// Muse Code's session start: tokens of the repository map it adds
        /// (0 leaves it out; at most 3,500).
        #[arg(long)]
        pack_tokens: Option<u64>,
        /// The project of an internal step (`hook muse pack`).
        #[arg(long)]
        project: Option<String>,
    },
    /// Call a project operation with arguments from a JSON file.
    Call {
        operation: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        arguments: Option<PathBuf>,
    },
    /// Create a consistent, private SQLite backup without stopping the app.
    ///
    /// Without PATH, the backup goes to the data folder's `backups` folder,
    /// where `graphicle offboard` finds it. Read-only mode needs a PATH
    /// outside the data folder.
    Backup { path: Option<PathBuf> },
    /// Restore a database into a new data directory; existing data is never overwritten.
    Restore { path: PathBuf },
    /// Copy a SQLite store (`reviews.sqlite3`, Graphicle 0.1.12 and
    /// earlier) into this data folder's new PostgreSQL store. Without PATH,
    /// the data folder's own `reviews.sqlite3`. The SQLite file is left as
    /// it is.
    ImportSqlite { path: Option<PathBuf> },
    /// Show or change settings, such as the answer model.
    ///
    /// `graphicle config set model anthropic` (or openai, or ollama) makes
    /// that provider the answer model; its key is read from the environment
    /// variable the configuration names, never written to the file.
    Config {
        #[command(subcommand)]
        action: Option<crate::terminal::ConfigAction>,
    },
    /// Show how to update Graphicle for the way it was installed, or check
    /// a signed publisher feed.
    ///
    /// Without --feed, nothing is downloaded and no network call is made.
    Update {
        #[arg(long, requires = "public_key")]
        feed: Option<String>,
        /// Base64 Ed25519 public key obtained independently from the publisher.
        #[arg(long, requires = "feed")]
        public_key: Option<String>,
        /// Download into this directory without installing or running the artifact.
        #[arg(long, requires = "feed")]
        output: Option<PathBuf>,
        /// Print JSON (the default when the output is not a terminal).
        #[arg(long)]
        json: bool,
    },
    /// Remove one project's data from the data folder, with a hash-chained
    /// deletion receipt that lists what was removed.
    ///
    /// The project's sources, memory, code graph and history go from the
    /// store, with its graph cache and its copies in the backups `graphicle
    /// backup` keeps in the data folder; other projects, in those backups
    /// too, stay. Without --apply, only the plan is shown and nothing
    /// changes; it ends with the command that carries it out. Nothing
    /// outside the data folder is touched: the plan names what it does not
    /// cover, such as backups written elsewhere.
    Offboard {
        /// The project: an id, a key or a synced folder.
        #[arg(long)]
        project: String,
        /// Carry out the plan with this hash, as the plan printed it.
        #[arg(long, value_name = "PLAN_HASH")]
        apply: Option<String>,
        /// Print JSON (the default when the output is not a terminal).
        #[arg(long)]
        json: bool,
    },
    /// Disconnect Graphicle everywhere, then say how to remove the program.
    Uninstall {
        /// Also delete the data folder, after confirmation.
        #[arg(long)]
        purge: bool,
        /// With --purge, also drop the PostgreSQL schema that holds the
        /// store, after a confirmation of its own; without it, the schema
        /// stays on the server.
        #[arg(long, requires = "purge")]
        drop_schema: bool,
        /// Confirm --purge (and --drop-schema) without asking.
        #[arg(long, short = 'y')]
        yes: bool,
        /// Print the JSON report.
        #[arg(long)]
        json: bool,
    },
    /// Print a provider configuration example with no credentials embedded
    /// (also `graphicle config example`).
    #[command(hide = true)]
    ConfigExample,
    /// Show the commands; `--all` adds the advanced ones, and a command's
    /// name shows its options.
    #[command(hide = true)]
    Help {
        #[arg(long)]
        all: bool,
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SessionsAction {
    /// Import completed turns not captured yet. Without --path, the client's
    /// own transcript folder is scanned; without --project, each transcript
    /// goes to the synced project containing its working directory, and
    /// transcripts from other folders are skipped.
    Import {
        /// claude-code, codex, muse (Muse Code), cursor or opencode.
        #[arg(long)]
        client: String,
        /// A transcript (.jsonl) or a folder of them; for opencode, its
        /// database (opencode.db).
        #[arg(long)]
        path: Option<PathBuf>,
        /// Only transcripts modified within this many hours.
        #[arg(long)]
        since_hours: Option<u64>,
        #[arg(long)]
        project: Option<String>,
        /// Newest transcripts first, at most this many (1 to 100000).
        #[arg(
            long,
            default_value_t = 2000,
            value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..=100_000)
        )]
        limit: usize,
        /// Then give the turns that earlier releases stored in the same
        /// project their lasting ids, from the client's own transcripts,
        /// once (what the capture hook asks for).
        #[arg(long, hide = true)]
        upgrade: bool,
        /// The folder the transcript's client says it is about (what
        /// Cursor's capture hook passes).
        #[arg(long, hide = true)]
        folder: Option<PathBuf>,
    },
    /// Forget every captured turn of a session with a hash-chained deletion
    /// receipt; its later turns are never captured.
    Forget {
        #[arg(long)]
        client: String,
        #[arg(long)]
        session_id: String,
        /// Also forget the same turns in sessions for which nothing shows
        /// which of the two was first (the reply names them).
        #[arg(long)]
        include_unproven: bool,
        #[arg(long)]
        project: Option<String>,
    },
    /// Captured turns around an anchor turn (the latest session by default).
    Timeline {
        #[arg(long)]
        session_id: Option<String>,
        /// Source id of a captured turn.
        #[arg(long)]
        anchor: Option<String>,
        #[arg(long, default_value_t = 3)]
        before: usize,
        #[arg(long, default_value_t = 3)]
        after: usize,
        #[arg(long)]
        project: Option<String>,
    },
    /// The context the session-start hook adds: reviewed memories and the
    /// latest captured turns (never drafts).
    Context {
        #[arg(long)]
        project: Option<String>,
    },
}
/// [`local::limits_note`]'s line on standard error, when a sync has one,
/// and the note on what one question reads of a larger project, when the
/// sync prints JSON (`json`, or not a terminal); its readable view lists
/// the same files and note ([`crate::terminal::sync_text`]).
fn note_limited(synced: &Value, json: bool) {
    if crate::terminal::human(json) {
        return;
    }
    if let Some(note) = local::limits_note(synced) {
        eprintln!("{note}");
    }
    if let Some(note) = synced["question_limits"].as_str() {
        eprintln!("graphicle: {note}");
    }
}
/// Print a JSON value, pretty, on standard output.
pub fn print(value: &Value) -> Result<()> {
    crate::printing::json(&serde_json::to_string_pretty(value)?)
}
fn arguments(path: Option<PathBuf>) -> Result<Value> {
    if let Some(path) = path {
        let bytes = std::fs::read(path)?;
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(Error::bad("Arguments exceed 16 MiB"));
        }
        let value: Value = serde_json::from_slice(&bytes)?;
        if !value.is_object() {
            return Err(Error::bad("Arguments must be a JSON object"));
        }
        Ok(value)
    } else {
        Ok(json!({}))
    }
}
/// Run the `graphicle` command line of the process with `extensions`
/// installed (see [`crate::extension::install`]), on a multi-threaded Tokio
/// runtime, and return the exit status for `main`. A command that fails
/// prints `graphicle: <message>` and ends the process at once with status 1,
/// without waiting for blocking work it started; so this returns 0.
/// `graphicle graph …` becomes the graph engine before any of that (see
/// [`crate::graph_command`]); this returns only if the engine is missing or
/// cannot start, with the status to exit with.
pub fn main_with(extensions: Extensions) -> i32 {
    let args: Vec<OsString> = std::env::args_os().collect();
    if let Some(engine_args) = crate::graph_command::requested(&args) {
        let prefix = &args[..args.len().saturating_sub(engine_args.len())];
        crate::db::set_read_only(
            prefix.iter().any(|arg| arg == "--read-only") || env_flag("GRAPHICLE_READ_ONLY"),
        );
        crate::graph_command::note_project(&args, engine_args);
        return crate::graph_command::exec(engine_args);
    }
    crate::extension::install(extensions);
    crate::fresh::allow_background_builds();
    crate::update_notice::allow();
    tokio::runtime::Builder::new_multi_thread()
        // Address space only until it is used: what a request makes a library
        // do has more room than the usual two megabytes.
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .expect("Failed building the Runtime")
        .block_on(async {
            let code = match run(std::env::args_os()).await {
                Ok(()) => {
                    // The new-release notice, when one is due.
                    crate::update_notice::finish();
                    0
                }
                Err(error) => {
                    // The common errors name the command that fixes them.
                    eprintln!("graphicle: {}", crate::terminal::explain(&error.message));
                    1
                }
            };
            // This process's served-token counts (`crate::metering`), waiting
            // at most a second for the store: a capture hook must not hold
            // up its client.
            crate::metering::flush_all(std::time::Duration::from_secs(1));
            // Request counts a server held while its SQLite store was busy
            // (`crate::request_tally`); only a server holds any.
            crate::request_tally::flush_all(std::time::Duration::from_secs(5));
            crate::local_inference::exit_if_loaded(code);
            if code != 0 {
                std::process::exit(code);
            }
            code
        })
}
/// The version `graphicle --version` prints after the program name: the
/// package version and the edition, `0.1.0 (core)`, or the edition an extension declares.
fn version() -> &'static str {
    match crate::core_capabilities::edition() {
        "pro" => concat!(env!("CARGO_PKG_VERSION"), " (pro)"),
        _ => concat!(env!("CARGO_PKG_VERSION"), " (core)"),
    }
}
/// The core's own command line, before any extension adds to it.
pub(crate) fn core_command() -> clap::Command {
    Cli::command()
}
/// The command-line interface of this process: the core commands, the
/// installed extensions' commands and the edition's version.
fn interface() -> clap::Command {
    let command = crate::extension::installed()
        .cli(core_command())
        .version(version());
    // Usage lines name the program as it is typed: clap takes the file
    // name, which on Windows is `graphicle.exe`.
    #[cfg(windows)]
    let command = command.bin_name("graphicle");
    // The short, grouped help; `graphicle help --all` lists
    // every command.
    let help = crate::terminal::help(&command, false);
    command.override_help(help)
}
/// Environment variables that configure features outside Graphicle Core
/// (hosted billing and the storefront). A program in which no installed extension
/// reads them refuses to serve while one is set, instead of serving every
/// workspace without a subscription allowance or usage reports.
const PRO_ENVIRONMENT: &[&str] = &["GRAPHICLE_BILLING_CONFIG", "GRAPHICLE_COMMERCE_CONFIG"];
/// The first of [`PRO_ENVIRONMENT`] that is set but read by none of `read`.
fn unread_environment(read: &[&str], set: impl Fn(&str) -> bool) -> Option<&'static str> {
    PRO_ENVIRONMENT
        .iter()
        .copied()
        .find(|name| set(name) && !read.contains(name))
}
/// `-`: the text on standard input (at most 1 MiB); else the text itself.
fn read_dash(text: String) -> Result<String> {
    if text != "-" {
        return Ok(text);
    }
    use std::io::Read;
    let mut read = String::new();
    std::io::stdin()
        .take(1024 * 1024)
        .read_to_string(&mut read)?;
    Ok(read)
}

/// The session, project and working tree of a long-context command (`ask
/// --pack`, `plan`), with the folder brought up to date first.
pub(crate) fn long_context_target(
    store: &crate::store::Store,
    config: &crate::model::Config,
    project: Option<String>,
) -> Result<(local::Session, String, Option<PathBuf>)> {
    let session = local::session(store, false)?;
    let resolved = local::resolve(store, &session, project.as_deref())?;
    let project = resolved.id.clone();
    let fresh = crate::fresh::ensure(
        store,
        &session,
        &project,
        crate::fresh::Options::ask(config),
    );
    fresh.tell();
    let folder = match resolved.folder.clone() {
        Some(folder) => Some(folder),
        None => {
            store.authorized_read(&session.workspace, &session.capability, "read", |db, _| {
                crate::folders::current_folder(db, &project)
            })?
        }
    };
    Ok((session, project, folder))
}
/// Whether the new-release notice ([`crate::update_notice`]) may follow
/// `command` (`None`: `graphicle` alone): a command people run at a terminal
/// that prints its readable view. Never the servers (`mcp`, `serve`, `open`),
/// hooks, session capture, workers, `update`, `uninstall`, a quiet sync or
/// JSON output.
fn notice_allowed(command: Option<&Command>) -> bool {
    use crate::terminal::ConfigAction;
    let json = match command {
        None
        | Some(Command::Config {
            action: None | Some(ConfigAction::Show { json: false }),
        }) => false,
        Some(
            Command::Setup { json, .. }
            | Command::Connect { json, .. }
            | Command::Disconnect { json, .. }
            | Command::Status { json, .. }
            | Command::Doctor { json, .. }
            | Command::Context { json, .. }
            | Command::Ask { json, .. }
            | Command::Plan { json, .. }
            | Command::Fix { json, .. }
            | Command::WorkState { json, .. }
            | Command::Config {
                action: Some(ConfigAction::Set { json, .. }),
            },
        ) => *json,
        Some(Command::Review(args)) => args.machine(),
        Some(Command::Sync { json, quiet, .. }) => *json || *quiet,
        Some(Command::Pixel(args)) => args.json,
        Some(Command::See(args)) => args.json,
        Some(Command::Wiki { action }) => match action {
            crate::project_wiki::Action::Build(args)
            | crate::project_wiki::Action::Update(args) => args.json || args.quiet,
            crate::project_wiki::Action::Check(args) => args.json,
            crate::project_wiki::Action::Hook(_) => false,
        },
        _ => return false,
    };
    crate::terminal::human(json)
}
/// Whether a backup would enter the data folder; canonicalization errors fail closed.
fn backup_writes_into_data_folder(path: Option<&Path>, data_folder: &Path) -> bool {
    let Some(path) = path else {
        return true;
    };
    let Ok(data_folder) = std::fs::canonicalize(data_folder) else {
        return true;
    };
    let mut parent = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    loop {
        let existing = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &parent
        };
        match std::fs::canonicalize(existing) {
            Ok(existing) => return existing.starts_with(&data_folder),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return true,
        }
        if !parent.pop() {
            return true;
        }
    }
}
/// Run one command line (`args` includes the program name). Usage errors,
/// `--help` and `--version` print and end the process, as clap does.
pub async fn run<I, T>(args: I) -> Result<()>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    Box::pin(run_inner(args)).await
}

async fn run_inner(args: Vec<OsString>) -> Result<()> {
    let extensions = crate::extension::installed();
    let interface = interface();
    let mut matches = match interface.clone().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) => crate::terminal::usage_error(&interface, error),
    };
    let context = CliContext::new(
        matches
            .get_one::<PathBuf>("data_dir")
            .cloned()
            .unwrap_or_else(local::data_dir),
        matches.get_one::<PathBuf>("config").cloned(),
    );
    // Read-only mode is set before any store opens, the extensions' too.
    crate::db::set_read_only(
        matches.get_flag("read_only")
            || std::env::var("GRAPHICLE_READ_ONLY")
                .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true")),
    );
    if let Some(command) = extensions.run_cli(&matches, &context) {
        return Box::pin(command).await;
    }
    let cli = match Cli::from_arg_matches_mut(&mut matches) {
        Ok(cli) => cli,
        Err(error) => error.format(&mut interface.clone()).exit(),
    };
    // The new-release check runs beside an interactive command (it does
    // nothing in a test's process); `main_with` prints the notice after it.
    crate::update_notice::start(
        notice_allowed(cli.command.as_ref()),
        &crate::terminal::config_path(
            cli.config.as_deref(),
            &cli.data_dir.clone().unwrap_or_else(local::data_dir),
        ),
    );
    // `graphicle` alone: this project's short status, or how to start. It
    // creates nothing (earlier builds opened the app).
    let Some(command) = cli.command else {
        let directory = cli.data_dir.unwrap_or_else(local::data_dir);
        return crate::terminal::home(&directory, cli.config.as_deref());
    };
    if let Command::Help { all, command } = &command {
        return crate::terminal::help_command(interface, *all, command);
    }
    // `main_with` hands `graphicle graph` to the engine before parsing; a
    // caller of this function gets the engine as a child process.
    if let Command::Graph { args } = &command {
        let code = crate::graph_command::status(args);
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    if let Command::DocumentWorker { path } = &command {
        let directory = cli.data_dir.unwrap_or_else(local::data_dir);
        let default_config = directory.join("models.json");
        let config_path = cli
            .config
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| default_config.is_file().then_some(default_config));
        let config = if let Some(ref cfg_path) = config_path {
            model::Config::load(Some(cfg_path))?
        } else {
            model::Config::load(None)?
        };
        let limits = crate::limits::Limits::from_environment(&config.limits)?;
        crate::limits::install(limits);
        let bytes =
            crate::agent_files::read_no_follow_bounded(path, crate::documents::max_binary())?;
        return print(&crate::documents::extract_in_process(
            path.file_name()
                .and_then(|p| p.to_str())
                .unwrap_or("source"),
            &bytes,
        )?);
    }
    if matches!(command, Command::ConfigExample) {
        return print(&crate::terminal::config_example());
    }
    if let Command::RedisWorker {
        queue_config,
        model_profile,
        once,
    } = &command
    {
        let bytes =
            crate::agent_files::read_no_follow_bounded(queue_config, 8192).map_err(|e| {
                if e.kind() == std::io::ErrorKind::InvalidData {
                    Error::bad("Queue configuration exceeds limits")
                } else {
                    e.into()
                }
            })?;
        let queue: crate::distributed::Queue = serde_json::from_slice(&bytes)?;
        crate::distributed::validate(&queue)?;
        let config = model::Config::load(cli.config.as_deref())?;
        let (_, profile) = config.profile(model_profile.as_deref())?;
        let password = resolve_queue_password(&queue, &config, profile)?;
        let credential = model::environment_credential(profile)
            .map_err(|_| Error::bad("Worker model credential unavailable"))?;
        let result = tokio::select! {
            result=Box::pin(crate::distributed::consume(&queue,&password,profile,credential.as_deref(),*once))=>result?,
            _=tokio::signal::ctrl_c()=>json!({"stopped":true})
        };
        return print(&result);
    }
    let directory = cli.data_dir.unwrap_or_else(local::data_dir);
    // Read-only mode: the commands that write the data folder outside its
    // store (or make or delete one) are refused before they start.
    if crate::db::read_only()
        && (matches!(
            &command,
            Command::Login { .. }
                | Command::RenewKey
                | Command::Init { .. }
                | Command::Setup { .. }
                | Command::Connect { .. }
                | Command::Disconnect { .. }
                | Command::Restore { .. }
                | Command::ImportSqlite { .. }
                | Command::Offboard { .. }
                | Command::Pixel(_)
                | Command::See(_)
                | Command::Sync { .. }
                | Command::Worker { .. }
                | Command::BuildGraph { .. }
                | Command::Sessions {
                    action: SessionsAction::Import { .. } | SessionsAction::Forget { .. }
                }
                | Command::Usage {
                    clear_pending: true,
                    ..
                }
                | Command::Uninstall { .. }
                | Command::Config {
                    action: Some(crate::terminal::ConfigAction::Set { .. })
                }
                | Command::Wiki {
                    action: crate::project_wiki::Action::Hook(_)
                }
        ) || matches!(
            &command,
            Command::Wiki {
                action: crate::project_wiki::Action::Build(args)
                    | crate::project_wiki::Action::Update(args)
            } if !args.dry_run
        ) || matches!(
            &command,
            Command::Wiki {
                action: crate::project_wiki::Action::Check(args)
            } if !args.no_model
        ))
    {
        return Err(Error::bad(crate::db::READ_ONLY_REFUSAL));
    }
    if crate::db::read_only()
        && let Command::Backup { path } = &command
        && backup_writes_into_data_folder(path.as_deref(), &directory)
    {
        return Err(Error::bad(
            "This store is open read-only (--read-only or GRAPHICLE_READ_ONLY=1); a backup would \
             be written into the data folder: name a backup file outside it, as in graphicle \
             backup /safe/place/graphicle.sqlite3",
        ));
    }
    if let Command::Hook {
        client,
        event,
        pack_tokens,
        project,
    } = &command
    {
        hook(&directory, client, event, *pack_tokens, project.as_deref());
        return Ok(());
    }
    if let Command::Restore { path } = command {
        return print(&local::restore(&path, &directory)?);
    }
    if let Command::ImportSqlite { path } = command {
        let path = path.unwrap_or_else(|| directory.join("reviews.sqlite3"));
        return print(&crate::import_sqlite::import(&path, &directory)?);
    }
    if let Command::Usage {
        since,
        json,
        clear_pending,
    } = &command
    {
        let log = crate::spend::log_path(&directory);
        let cleared = if *clear_pending {
            Some(crate::spend::clear_pending(&directory)?)
        } else {
            None
        };
        let mut report = crate::spend::report(&crate::spend::read(&directory)?, since.as_deref())?;
        report["pending"] = json!(crate::spend::pending(&directory, chrono::Utc::now())?);
        if let Some(cleared) = cleared {
            report["cleared_pending"] = json!(cleared);
        }
        if crate::terminal::human(*json) {
            if let Some(cleared) = cleared {
                println!("Removed {cleared} reservation(s) of calls not logged yet.");
            }
            print!("{}", crate::spend::report_text(&report, &log));
        } else {
            report["log"] = json!(log);
            print(&report)?;
        }
        return Ok(());
    }
    if let Command::Uninstall {
        purge,
        drop_schema,
        yes,
        json,
    } = command
    {
        return crate::disconnect::uninstall(&directory, purge, drop_schema, yes, json);
    }
    // Commands that read the data folder without creating it.
    match command {
        Command::Config { action } => {
            return crate::terminal::config_command(action, &directory, cli.config.as_deref());
        }
        Command::Doctor {
            fix,
            project,
            port,
            json,
        } => {
            let report = crate::terminal::doctor(&crate::terminal::Doctor {
                directory: &directory,
                config: cli.config.as_deref(),
                project: project.as_deref(),
                fix,
                port,
            })?;
            crate::terminal::emit(&report, json, crate::terminal::doctor_text)?;
            if report["ok"] != true {
                std::process::exit(1);
            }
            return Ok(());
        }
        Command::Update {
            feed: None, json, ..
        } => {
            return crate::terminal::emit(
                &crate::terminal::update_instructions(),
                json,
                crate::terminal::update_text,
            );
        }
        // The Git hooks' quiet sync never creates a data folder.
        Command::Sync { quiet: true, .. } if !crate::db::Database::exists(&directory) => {
            return Ok(());
        }
        // Offboarding never creates one.
        Command::Offboard { .. } if !crate::db::Database::exists(&directory) => {
            return Err(Error::bad(format!(
                "There is no Graphicle data folder at {}: nothing to offboard",
                directory.display()
            )));
        }
        // An agent's server never creates one either: it says what to run.
        Command::Mcp { .. } if !crate::db::Database::exists(&directory) => {
            return Err(Error::bad(format!(
                "Graphicle is not set up yet: its data folder {} is missing. In your repository, run `graphicle setup`.",
                directory.display()
            )));
        }
        // Of a folder's quiet syncs, one runs and one waits to look at the
        // folder after it. Any other would only wait to do the same.
        Command::Sync {
            quiet: true,
            ref path,
            ..
        } if !crate::fresh::quiet_turn(&directory, path.as_deref()) => return Ok(()),
        _ => {}
    }
    // A data folder the file system refuses (a sandbox that keeps the home
    // folder read-only) is named.
    let store = match &command {
        Command::Sync { quiet, .. } => crate::sync_wait::open(&directory, *quiet),
        _ => Store::open(&directory),
    }
    .map_err(|error| crate::agent_files::naming(&directory, error))?;
    if let Some(note) = crate::terminal::note_data_version(&store.directory)
        && std::io::stderr().is_terminal()
    {
        eprintln!("graphicle: {note}");
    }
    let default_config = store.directory.join("models.json");
    let config_path = cli
        .config
        .or_else(|| default_config.is_file().then_some(default_config));
    let config = model::Config::load(config_path.as_deref())?;
    // The size limits of whoever runs this program: the configuration
    // file's `limits`, then `GRAPHICLE_MAX_*`.
    let limits = crate::limits::Limits::from_environment(&config.limits)?;
    crate::limits::install(limits);
    // Whether a sync reads tracked files an ignore pattern matches.
    crate::local::install_tracked_ignored(&config);
    let store = store.with_limits(limits);
    let app = App::new(store.clone(), config.clone(), vec![])?;
    match command {
        Command::Setup {
            path,
            yes,
            clients,
            no_capture,
            no_hooks,
            no_instructions,
            switch_from_graphify,
            guards,
            prompt_context,
            tools,
            json,
        } => crate::setup::setup(
            &store,
            &config,
            &crate::setup::Options {
                path,
                yes,
                clients,
                no_capture,
                no_hooks,
                no_instructions,
                switch_from_graphify,
                json,
                config: config_path.clone(),
                guards,
                prompt_context,
                tools: tools.as_deref().map(api::ToolSet::parse).transpose()?,
            },
        ),
        Command::Connect {
            client: None,
            config_path,
            name,
            all,
            json,
            project,
            replace,
            hooks,
            work_state,
            // Without a client, every agent found is set up for the code
            // graph, as setup does (`--graph`).
            graph: _,
            allow_learning: _,
            guards,
            tools,
        } => {
            if config_path.is_some() || name.is_some() {
                return Err(Error::bad(
                    "Name a client to use --config-path or --name, for example graphicle connect cursor --name NAME",
                ));
            }
            crate::setup::connect_found(
                &store,
                &crate::setup::ConnectFound {
                    all,
                    project,
                    replace,
                    hooks,
                    work_state,
                    json,
                    guards,
                    tools: tools.as_deref().map(api::ToolSet::parse).transpose()?,
                },
            )
        }
        Command::Connect {
            client: Some(client),
            config_path,
            project,
            name,
            replace,
            hooks,
            work_state,
            graph,
            allow_learning,
            guards,
            tools,
            json,
            ..
        } => {
            let cwd = std::env::current_dir()?;
            crate::setup::print_connect(
                &crate::agent_setup::connect(
                    &store,
                    &crate::agent_setup::Connect {
                        client: &client,
                        config_path: config_path.as_deref(),
                        project: project.as_deref(),
                        name: name.as_deref(),
                        replace,
                        hooks,
                        work_state,
                        graph,
                        allow_learning,
                        tools: tools.as_deref().map(api::ToolSet::parse).transpose()?,
                        guards,
                        cwd: &cwd,
                    },
                )?,
                json,
            )
        }
        Command::Disconnect { client, all, json } => crate::disconnect::disconnect(
            Some(&store),
            &store.directory,
            &crate::disconnect::Disconnect { client, all, json },
        ),
        Command::Uninstall { .. } => unreachable!(),
        Command::Sessions { action } => sessions(&store, action),
        Command::WorkState {
            project,
            list,
            include_closed,
            json,
        } => {
            let session = local::session(&store, false)?;
            let project = local::project(&store, &session, project.as_deref())?;
            let reply = store.work_state_read(
                &session.workspace,
                &session.capability,
                &json!({"repository_id":project,"list":list,"include_closed":include_closed}),
            )?;
            if json {
                print(&reply)
            } else {
                println!("{}", reply["text"].as_str().unwrap_or_default());
                Ok(())
            }
        }
        Command::Hook { .. } => unreachable!(),
        Command::Graph { .. } => unreachable!(),
        Command::Update {
            feed: Some(feed),
            public_key: Some(public_key),
            output,
            ..
        } => {
            let client = model::client_with_timeout(std::time::Duration::from_secs(300))?;
            let result = if let Some(output) = output {
                crate::releases::download(&store, &client, &feed, &public_key, &output).await?
            } else {
                crate::releases::check(&store, &client, &feed, &public_key).await?
            };
            print(&result)
        }
        Command::Update { .. } => crate::terminal::emit(
            &crate::terminal::update_instructions(),
            false,
            crate::terminal::update_text,
        ),
        Command::Backup { path } => {
            let path = match path {
                Some(path) => path,
                None => crate::offboard::backup_path(&store)?,
            };
            print(&store.backup(&path)?)
        }
        Command::Offboard {
            project,
            apply,
            json,
        } => {
            let session = local::session(&store, false)?;
            let reply = match apply {
                Some(hash) => crate::offboard::apply(&store, &session, &project, &hash)?,
                None => crate::offboard::plan(&store, &session, &project)?,
            };
            crate::terminal::emit(&reply, json, crate::offboard::text)
        }
        Command::DocumentWorker { .. } => unreachable!(),
        Command::Restore { .. } => unreachable!(),
        Command::ImportSqlite { .. } => unreachable!(),
        Command::RedisWorker { .. } => unreachable!(),
        Command::Init { name } => {
            let session = if store.directory.join("local-session.json").exists() {
                local::session(&store, false)?
            } else {
                let created = store.create_workspace(&name)?;
                let session = local::Session {
                    workspace: s(&created, "id").into(),
                    capability: s(&created, "capability").into(),
                    project: None,
                };
                local::save_session(&store, &session)?;
                session
            };
            print(
                &json!({"workspace":session.workspace,"data_directory":store.directory.as_ref(),"access_key":"saved in the private local session file","next":"graphicle sync /path/to/project"}),
            )
        }
        Command::RenewKey => {
            let session = local::session(&store, false)?;
            let mut renewed = local::renew_owner_key(&store, &session)?;
            renewed["access_key"] = json!("saved in the private local session file");
            renewed["data_directory"] = json!(store.directory.as_ref());
            renewed["next"] = json!(
                "Restart running Graphicle programs and agents, and give the new key to whatever used the old one. Members' keys (other_keys, newest first), connections, model settings, search backends, the job queue's address, saved credentials and sign-in settings stay: somebody who had the old key could have added or changed some, so look through them now"
            );
            print(&renewed)
        }
        Command::Login {
            workspace,
            key_env,
            project,
        } => {
            let token = std::env::var(key_env)
                .map_err(|_| Error::bad("Credential environment variable is unavailable"))?;
            store.workspace(&workspace, &token)?;
            // An id, a key or a folder, saved as the project's id.
            let project = match project {
                Some(value) => {
                    let cwd = std::env::current_dir().ok();
                    Some(
                        store
                            .resolve_project(
                                &workspace,
                                &token,
                                Some(&value),
                                cwd.as_deref(),
                                None,
                            )?
                            .id,
                    )
                }
                None => None,
            };
            let session = local::Session {
                workspace,
                capability: token,
                project,
            };
            local::save_session(&store, &session)?;
            print(&json!({"connected":true,"workspace":session.workspace}))
        }
        Command::Sync {
            path,
            project,
            background,
            no_graph,
            no_link,
            wait,
            json,
            quiet,
        } => {
            let drain_links = !(no_link || env_flag(NO_LINK_DRAIN_ENV));
            if quiet {
                // A hook's sync changes nothing that is not a project's.
                let Ok(session) = local::session(&store, false) else {
                    return Ok(());
                };
                let path = match path {
                    Some(path) => path,
                    None => enclosing_folder(&store, &session, project.as_deref()),
                };
                return crate::fresh::sync_quiet_options(
                    &store,
                    &session,
                    &path,
                    project.as_deref(),
                    no_graph,
                    background,
                    drain_links,
                );
            }
            let mut session = local::session(&store, true)?;
            // In a subfolder of a set-up project, `graphicle sync` syncs that
            // project, never a new one of the subfolder.
            let path = match path {
                Some(path) => path,
                None => enclosing_folder(&store, &session, project.as_deref()),
            };
            let mut synced = crate::fresh::locked(&store, &path, || {
                local::sync(&store, &mut session, &path, project.as_deref())
            })?;
            note_limited(&synced, json);
            // Every synced project gets
            // its code graph, in the foreground by default.
            let repository = s(&synced, "repository_id").to_string();
            synced["graph"] = if no_graph {
                local::graph_report(&store, &session, &repository)?
            } else if background {
                let mut report = local::graph_report(&store, &session, &repository)?;
                if report["status"] == "queued" {
                    local::spawn_graph_build(&store.directory, &repository)?;
                    report["status"] = json!("background");
                }
                report
            } else {
                local::sync_graph_options(&store, &session, &repository, true, drain_links)?
            };
            let waited = if wait {
                crate::sync_wait::complete(&store, &session, &repository, &mut synced)
            } else {
                Ok(())
            };
            crate::terminal::emit(&synced, json, crate::terminal::sync_text)?;
            waited
        }
        Command::BuildGraph { project } => {
            let session = local::session(&store, false)?;
            let project = local::project(&store, &session, Some(&project))?;
            let drain_links = !env_flag(NO_LINK_DRAIN_ENV);
            print(&local::build_graph_options(
                &store,
                &session,
                &project,
                false,
                drain_links,
            )?)
        }
        Command::Open { path, port } => {
            let mut session = local::session(&store, !crate::db::read_only())?;
            if let Some(path) = path {
                let synced = crate::fresh::locked(&store, &path, || {
                    local::sync(&store, &mut session, &path, None)
                })?;
                note_limited(&synced, false);
                crate::terminal::emit(&synced, false, crate::terminal::sync_text)?;
            } else if let Ok(resolved) = local::resolve(&store, &session, None) {
                // The app opens on this folder's project (not saved).
                session.project = Some(resolved.id);
            }
            // This data folder's server already on the port: sign in to it.
            if let Some(url) =
                crate::terminal::reuse_server(&store.directory, &session, port).await?
            {
                return crate::terminal::show_url_in(&store.directory, &url);
            }
            Box::pin(serve(
                store,
                config,
                ServeOptions {
                    listen: "127.0.0.1".parse().unwrap(),
                    port,
                    open: true,
                    no_worker: env_flag(NO_WORKER_ENV) || crate::db::read_only(),
                    learning: false,
                    work_state: false,
                    mcp: api::McpOptions::default(),
                    public_origin: None,
                    jobs: crate::serve_jobs::ServeJobs::chosen(None)?,
                    session: Some(session),
                },
            ))
            .await
        }
        Command::Serve {
            listen,
            port,
            open,
            no_worker,
            mcp_learning,
            mcp_work_state,
            mcp_tools,
            mcp_set,
            public_origin,
            jobs,
        } => {
            // The HTTP route: no pull-request tools, and `repo` names no
            // folder of this machine.
            let mcp = api::McpOptions {
                tools: api::ToolSet::parse(&mcp_tools)?,
                fixed: api::fixed_switches(&mcp_set)?,
                ..Default::default()
            };
            let session = if crate::db::read_only() {
                if open {
                    Some(local::session(&store, false)?)
                } else {
                    local::session(&store, false).ok()
                }
            } else {
                Some(local::session(&store, true)?)
            };
            Box::pin(serve(
                store,
                config,
                ServeOptions {
                    listen,
                    port,
                    open,
                    no_worker: no_worker || env_flag(NO_WORKER_ENV) || crate::db::read_only(),
                    learning: mcp_learning,
                    work_state: mcp_work_state,
                    mcp,
                    public_origin,
                    jobs: crate::serve_jobs::ServeJobs::chosen(jobs)?,
                    session,
                },
            ))
            .await
        }
        Command::Worker { once } => {
            model::set_hosted_mode(model::hosted_environment()?);
            let worker = Worker::new(store, config)?;
            if once {
                let (processed, linked) = Box::pin(worker.once_linking()).await?;
                if let Some(workspace) = linked {
                    Box::pin(worker.link_what_waits(workspace)).await?;
                }
                print(&json!({"processed":processed}))
            } else {
                let signal = shutdown_signal()?;
                let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
                let workers = vec![
                    tokio::spawn(maintenance_loop(worker.clone(), shutdown_rx.clone())),
                    tokio::spawn(worker_loop(worker, &[], shutdown_rx)),
                ];
                signal.await;
                let _ = shutdown_tx.send(true);
                Box::pin(join_with_grace(workers, WORKER_SHUTDOWN_GRACE)).await;
                Ok(())
            }
        }
        Command::Mcp {
            project,
            workspace,
            or_workspace,
            allow_learning,
            work_state,
            tools,
            set,
            pull_requests,
            manifest,
        } => {
            let session = local::session(&store, false)?;
            // A project connection, or with --workspace a workspace
            // connection, which has no project of its own.
            let project = if workspace {
                None
            } else {
                match local::project(&store, &session, project.as_deref()) {
                    Ok(found) => Some(found),
                    // A folder outside every synced project: the workspace.
                    Err(error) if or_workspace => {
                        eprintln!(
                            "graphicle mcp: {}; serving the workspace's projects",
                            error.message.trim_end_matches('.')
                        );
                        None
                    }
                    Err(error) => return Err(error),
                }
            };
            // The flags of a project connection that a workspace has no
            // project for.
            let workspace = project.is_none();
            let work_state = work_state && !workspace;
            let cwd = std::env::current_dir()?;
            // The pull-request tools run gh in this process's folder, so it
            // must be the project's own; a workspace
            // connection has none (clap refuses --pull-requests with
            // --workspace).
            if pull_requests
                && store
                    .find_project(
                        &session.workspace,
                        &session.capability,
                        None,
                        Some(&cwd),
                        None,
                    )?
                    .is_none_or(|found| project.as_deref() != Some(found.id.as_str()))
            {
                return Err(Error::bad(
                    "--pull-requests runs gh in this folder: start graphicle mcp in the folder of the project it serves",
                ));
            }
            // The projects whose waiting graphs the connection builds: its
            // own, or those a workspace recall searches by default, in its
            // order (at most 8). A project past them that a call names with
            // `repo` is read at its latest episode, as during any drain.
            let drained: Vec<String> = match &project {
                Some(project) => vec![project.clone()],
                None => store.workspace_projects(&session.workspace, &session.capability)?,
            };
            let mut app = app;
            app.mcp_learning = allow_learning;
            app.mcp_work_state = work_state;
            app.mcp = api::McpOptions {
                tools: api::ToolSet::parse(&tools)?,
                fixed: api::fixed_switches(&set)?,
                pull_requests,
                cwd: Some(cwd),
            };
            // A fixed scope must match the connection.
            match (
                app.mcp
                    .fixed
                    .get(api::RECALL_SCOPE)
                    .and_then(|v| v.as_str()),
                workspace,
            ) {
                (Some("project"), true) => {
                    return Err(Error::bad(
                        "--set scope=project serves one project: leave out --workspace",
                    ));
                }
                (Some("workspace"), false) => {
                    return Err(Error::bad(
                        "--set scope=workspace serves the workspace: add --workspace",
                    ));
                }
                _ => {}
            }
            if manifest {
                return print(&api::manifest(
                    &app,
                    &session.workspace,
                    &session.capability,
                    project.as_deref(),
                )?);
            }
            // SIGTERM and SIGINT end the session as a closed input does:
            // handled, they no longer kill the process in the middle
            // of a projection. Installed before the drain starts.
            let shutdown = shutdown_signal()?;
            tokio::pin!(shutdown);
            // The connection's projects get their code graphs without a
            // separately started worker. Under `--read-only`, skip the
            // write-draining thread so read-only MCP sessions never attempt
            // background job leases or writes.
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let drain = if crate::db::read_only() {
                None
            } else {
                let (store, stop) = (store.clone(), stop.clone());
                let drain_links = !env_flag(NO_LINK_DRAIN_ENV);
                Some(std::thread::spawn(move || {
                    for project in drained {
                        if stop.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        if let Err(error) = crate::jobs::drain_projection_options(
                            &store,
                            &project,
                            Some(&stop),
                            drain_links,
                        ) {
                            eprintln!("graphicle mcp: {}", error.message);
                        }
                    }
                }))
            };
            let mut input = stdin_lines(MCP_MESSAGE_LIMIT);
            let mut stdout = tokio::io::stdout();
            let mut connection = api::McpSession::default();
            let freshness = crate::fresh::Options::answer(&config);
            let served: Result<()> = loop {
                let read = tokio::select! {
                    read = input.recv() => read,
                    () = &mut shutdown => break Ok(()),
                };
                let line = match read {
                    // The client closed its input.
                    None => break Ok(()),
                    Some(Ok(line)) if line.is_empty() => break Ok(()),
                    Some(Ok(line)) => line,
                    Some(Err(error)) => break Err(error.into()),
                };
                if line.len() as u64 > MCP_MESSAGE_LIMIT {
                    break Err(Error::bad("MCP message exceeds 16 MiB"));
                }
                let request: Value = match serde_json::from_slice(&line) {
                    Ok(request) => request,
                    Err(error) => break Err(error.into()),
                };
                // The easy flow's freshness, before every tool call of a
                // project connection; a workspace connection
                // reads each project as of its last sync.
                let fresh = match &project {
                    Some(project) if request["method"] == "tools/call" => {
                        Some(crate::fresh::ensure(&store, &session, project, freshness))
                    }
                    _ => None,
                };
                let reply = match &project {
                    Some(project) => api::mcp_session(
                        &app,
                        &session.workspace,
                        &session.capability,
                        project,
                        &request,
                        &mut connection,
                    ),
                    None => api::mcp_workspace_session(
                        &app,
                        &session.workspace,
                        &session.capability,
                        &request,
                        &mut connection,
                    ),
                };
                if let Some(mut value) = reply {
                    if let Some(fresh) = &fresh {
                        fresh.attach_mcp(&mut value);
                    }
                    let mut reply = value.to_string().into_bytes();
                    reply.push(b'\n');
                    if let Err(error) = async {
                        stdout.write_all(&reply).await?;
                        stdout.flush().await
                    }
                    .await
                    {
                        break Err(error.into());
                    }
                }
            };
            // The session ended (the client closed its input or went away, a
            // signal, or an unreadable message): finish the job in hand, so
            // its lease is released rather than left to expire, and start no
            // other.
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(drain) = drain {
                let _ = tokio::task::spawn_blocking(move || drain.join()).await;
            }
            served
        }
        Command::Status { project, json } => {
            let session = local::session(&store, false)?;
            let resolved = local::resolve(&store, &session, project.as_deref())?;
            // The easy flow's freshness: the folder's few changed files first.
            let fresh = crate::fresh::ensure(
                &store,
                &session,
                &resolved.id,
                crate::fresh::Options::answer(&config),
            );
            let mut status = api::command_async(
                &app,
                &session.workspace,
                &session.capability,
                "status",
                &json!({"repository_id":resolved.id}),
            )
            .await?;
            fresh.attach(&mut status);
            if crate::terminal::human(json) {
                // The freshness line is the view's "Changes".
                let mut view =
                    crate::terminal::overview(&store, &session, &resolved, status, &config)?;
                view.changes =
                    crate::terminal::changes_line(&store, &session, &resolved.id, &fresh);
                crate::terminal::say(&crate::terminal::status_text(
                    &view,
                    crate::terminal::Style::detect(),
                ))?;
                // For people only: the JSON keeps its keys.
                match crate::import_links::status_line(&store, &session) {
                    Some(line) => crate::terminal::say(&line),
                    None => Ok(()),
                }
            } else {
                fresh.tell();
                print(&status)
            }
        }
        Command::Jobs { project, job } => {
            let session = local::session(&store, false)?;
            let project = local::project(&store, &session, project.as_deref())?;
            print(&store.job_status(
                &session.workspace,
                &session.capability,
                &json!({"repository_id":project,"job_id":job}),
            )?)
        }
        Command::Context {
            question,
            project,
            workspace,
            max_tokens,
            max_chars,
            notes_first,
            no_identifier_route,
            code_first,
            query_focus,
            identifier_arm,
            more_files,
            local_embedding_profile,
            local_reranker_profile,
            json,
            graph_only,
        } => {
            // `-`: the question on standard input (the prompt hook's way, so
            // a prompt never meets the command line's size limits).
            let question = if question == "-" {
                use std::io::Read;
                let mut read = String::new();
                std::io::stdin()
                    .take(1024 * 1024)
                    .read_to_string(&mut read)?;
                read
            } else {
                question
            };
            let session = crate::phase::phase("context_session", || local::session(&store, false))?;
            // With --workspace the project only comes first,
            // and none is needed outside every synced folder.
            let resolved = crate::phase::phase("context_resolve", || {
                match (workspace, project.as_deref()) {
                    (true, None) => local::find(&store, &session),
                    (_, requested) => local::resolve(&store, &session, requested).map(Some),
                }
            })?;
            // Outside a project, a person is told which project answers.
            let origin = resolved
                .as_ref()
                .filter(|_| !workspace)
                .and_then(|resolved| crate::terminal::origin_note(&store, &session, resolved));
            let project = resolved.map(|resolved| resolved.id);
            // The easy flow's freshness for the project (a workspace read
            // reads the other projects as of their last sync).
            let fresh = match &project {
                Some(project) => crate::phase::phase("context_freshness", || {
                    crate::fresh::ensure(
                        &store,
                        &session,
                        project,
                        crate::fresh::Options::answer(&config),
                    )
                }),
                None => crate::fresh::Outcome::default(),
            };
            // A budget in tokens alone keeps 4 characters a token, as before;
            // neither keeps the packet hook-sized.
            let max_chars = match (max_chars, max_tokens) {
                (Some(chars), _) => chars,
                (None, Some(tokens)) => tokens.saturating_mul(4),
                (None, None) => crate::query::PUSH_CHARS,
            };
            let max_tokens = max_tokens.unwrap_or(3000);
            let mut args = json!({"repository_id":project,"question":question,"max_tokens":max_tokens,"max_chars":max_chars.clamp(2000,64000),"local_embedding_profile":local_embedding_profile,"local_reranker_profile":local_reranker_profile});
            if workspace {
                args["scope"] = json!("workspace");
            }
            if notes_first {
                args["notes_first"] = json!(true);
            }
            // The code-question switches, when given (crate::code_question).
            for (field, value) in [
                ("code_first", code_first),
                ("query_focus", query_focus),
                ("identifier_arm", identifier_arm),
            ] {
                if let Some(value) = value {
                    args[field] = match value.as_str() {
                        "true" => json!(true),
                        "false" => json!(false),
                        _ => json!("auto"),
                    };
                }
            }
            if let Some(count) = more_files {
                args["more_files"] = json!(count);
            }
            if graph_only {
                args["graph_only"] = json!(true);
            }
            // Read outside MCP: excerpts continue at a line of the file.
            args["continue_with"] = json!("file");
            // The identifier route unless --no-identifier-route (the HTTP
            // API and the SDKs leave it off unless a call asks).
            args[crate::identifier_route::FIELD] = json!(!no_identifier_route);
            let mut packet = crate::phase::phase("context_packet", || {
                api::command(
                    &app,
                    &session.workspace,
                    &session.capability,
                    "context",
                    &args,
                )
            })?;
            fresh.attach(&mut packet);
            if !no_identifier_route && packet[crate::identifier_route::REPORT].is_object() {
                packet[crate::identifier_route::REPORT]["defaulted"] = json!(true);
            }
            // On a terminal the note is part of the readable packet.
            if !crate::terminal::human(json) {
                fresh.tell();
            }
            let printed = crate::terminal::emit_text(&packet, json, |packet, style| {
                crate::terminal::with_origin(
                    origin.as_deref(),
                    style,
                    crate::terminal::context_text(packet, style),
                )
            })?;
            // Served on the command line: metered (`crate::metering`).
            crate::metering::served_locally(
                &store,
                &session.workspace,
                &session.capability,
                project.as_deref().unwrap_or(""),
                "context",
                &printed,
            );
            Ok(())
        }
        Command::Pack {
            question,
            project,
            budget,
            format,
            tokenizer,
            bytes_per_token,
            order,
            line_numbers,
            sections,
            layout,
            prefix_share,
            out,
        } => {
            let question = match question.as_deref() {
                Some("-") => {
                    use std::io::Read;
                    let mut read = String::new();
                    std::io::stdin()
                        .take(1024 * 1024)
                        .read_to_string(&mut read)?;
                    read
                }
                Some(question) => question.to_string(),
                None => String::new(),
            };
            let session = local::session(&store, false)?;
            let resolved = local::resolve(&store, &session, project.as_deref())?;
            let project = resolved.id;
            let fresh = crate::fresh::ensure(
                &store,
                &session,
                &project,
                crate::fresh::Options::answer(&config),
            );
            fresh.tell();
            let mut args = json!({"repository_id":project,"question":question,
                "budget":budget.unwrap_or(crate::code_pack::DEFAULT_BUDGET as u64),
                "order":order,"line_numbers":line_numbers,
                "style":if format == "xml" {"xml"} else {"markdown"}});
            if let Some(sections) = sections {
                args["sections"] = json!(sections);
            }
            if let Some(tokenizer) = &tokenizer {
                args["tokenizer"] = json!(tokenizer.to_string_lossy());
            }
            if let Some(rate) = bytes_per_token {
                args["bytes_per_token"] = json!(rate);
            }
            if let Some(layout) = &layout {
                args["layout"] = json!(layout);
            }
            if let Some(share) = prefix_share {
                args["prefix_share"] = json!(share);
            }
            let pack = store.project_pack(&session.workspace, &session.capability, &args)?;
            let text = if format == "json" {
                format!("{pack}\n")
            } else {
                crate::code_pack::text(&pack)
            };
            match &out {
                Some(path) => {
                    std::fs::write(path, &text)
                        .map_err(|e| Error::bad(format!("Cannot write {}: {e}", path.display())))?;
                    eprintln!(
                        "graphicle: packed {} tokens of {} files into {} ({} s)",
                        pack["tokens"],
                        pack["included"].as_array().map_or(0, Vec::len),
                        path.display(),
                        pack["seconds"]
                    );
                }
                None if format == "json" => crate::printing::json(&pack.to_string())?,
                None => crate::printing::machine(&text)?,
            }
            Ok(())
        }
        Command::Ask {
            question,
            project,
            workflow,
            retain,
            max_calls,
            pack: true,
            budget,
            model,
            layout,
            prefix_share,
            json,
        } => {
            let _ = (workflow, retain, max_calls);
            let question = read_dash(question)?;
            let (session, project, folder) = long_context_target(&store, &config, project)?;
            let run = crate::long_context::Run {
                store: &store,
                session: &session,
                config: &config,
                project,
                folder,
                model,
                budget,
                layout,
                prefix_share,
                json,
            };
            Box::pin(crate::long_context::ask(run, &question)).await
        }
        Command::Fix {
            issue,
            issue_file,
            test,
            rounds,
            budget,
            branch,
            commit,
            timeout,
            project,
            model,
            layout,
            prefix_share,
            focus,
            json,
        } => {
            if focus.len() > crate::fix::MAX_FOCUS {
                return Err(Error::bad(format!(
                    "--focus takes at most {} passages",
                    crate::fix::MAX_FOCUS
                )));
            }
            let focus = focus
                .iter()
                .map(|spec| crate::fix::parse_focus(spec).map_err(Error::bad))
                .collect::<Result<Vec<_>>>()?;
            let issue = match (issue, issue_file) {
                (Some(text), None) => read_dash(text)?,
                (None, Some(path)) => {
                    use std::io::Read;
                    let mut text = String::new();
                    std::fs::File::open(&path)
                        .map_err(|e| Error::bad(format!("Cannot read {}: {e}", path.display())))?
                        .take(1024 * 1024)
                        .read_to_string(&mut text)?;
                    text
                }
                _ => return Err(Error::bad("Give the issue's text, or --issue-file FILE")),
            };
            let (session, project, folder) = long_context_target(&store, &config, project)?;
            let settings = config.fix.clone().unwrap_or_default();
            let run = crate::long_context::Run {
                store: &store,
                session: &session,
                config: &config,
                project,
                folder,
                model,
                budget,
                layout,
                prefix_share,
                json,
            };
            Box::pin(crate::fix::fix(
                run,
                crate::fix::Options {
                    issue,
                    test: test.or(settings.test),
                    rounds: rounds as usize,
                    branch,
                    commit,
                    timeout: std::time::Duration::from_secs(
                        timeout.or(settings.timeout_seconds).unwrap_or(600),
                    ),
                    focus,
                },
            ))
            .await
        }
        Command::Pixel(args) => {
            let (session, project, folder) =
                long_context_target(&store, &config, args.project.clone())?;
            let run = crate::long_context::Run {
                store: &store,
                session: &session,
                config: &config,
                project,
                folder,
                model: args.model.clone(),
                budget: Some(args.budget),
                layout: Some("cache".into()),
                prefix_share: None,
                json: args.json,
            };
            Box::pin(crate::pixel::pixel(run, args)).await
        }
        Command::See(args) => Box::pin(crate::computer::see(&store, &config, args)).await,
        Command::Wiki { action } => {
            Box::pin(crate::project_wiki::command(&store, &config, action)).await
        }
        Command::Plan {
            request,
            project,
            budget,
            model,
            layout,
            prefix_share,
            json,
        } => {
            let request = read_dash(request)?;
            let (session, project, folder) = long_context_target(&store, &config, project)?;
            let run = crate::long_context::Run {
                store: &store,
                session: &session,
                config: &config,
                project,
                folder,
                model,
                budget,
                layout,
                prefix_share,
                json,
            };
            Box::pin(crate::long_context::plan(run, &request)).await
        }
        Command::Review(args) => {
            let (session, project, folder) =
                long_context_target(&store, &config, args.project.clone())?;
            let run = crate::long_context::Run {
                store: &store,
                session: &session,
                config: &config,
                project,
                folder,
                model: args.model.clone(),
                budget: args.budget,
                layout: args.layout.clone().or_else(|| Some("cache".into())),
                prefix_share: args.prefix_share,
                json: args.machine(),
            };
            Box::pin(crate::review::review(run, args)).await
        }
        Command::Ask {
            question,
            project,
            workflow,
            retain,
            max_calls,
            json,
            ..
        } => {
            // `basic` with its default contract (grounded-v2) answers unless
            // the caller opts into `reflect`, the workflow that checks
            // an answer before it may be kept as a draft.
            if retain && workflow != "reflect" {
                return Err(Error::bad(
                    "--retain needs --workflow reflect, which checks the answer before saving it",
                ));
            }
            let session = local::session(&store, false)?;
            let resolved = local::resolve(&store, &session, project.as_deref())?;
            let human = crate::terminal::human(json);
            // Outside a project, a person is told which project answers.
            let origin = human
                .then(|| crate::terminal::origin_note(&store, &session, &resolved))
                .flatten();
            let project = resolved.id;
            // The folder's few changed files first; the build below then
            // gives them their code graph.
            let fresh = crate::fresh::ensure(
                &store,
                &session,
                &project,
                crate::fresh::Options::ask(&config),
            );
            // On a terminal the note is part of the readable answer.
            if !human {
                fresh.tell();
            }
            // The project's waiting projection first, so the
            // answer reads its current code graph (the wait loop below runs
            // the answer before priority -1 work).
            local::build_graph(&store, &session, &project, true)?;
            // No answer model: the evidence, as `context` prints it, and the
            // command that adds one (exit status 0).
            if crate::terminal::no_answer_model(&store, &session, &config) {
                let mut packet = api::command(
                    &app,
                    &session.workspace,
                    &session.capability,
                    "context",
                    &json!({"repository_id":project,"question":question,"max_tokens":3000,"max_chars":12000}),
                )?;
                fresh.attach(&mut packet);
                return crate::terminal::evidence_without_model(&packet, human, origin.as_deref());
            }
            let mut request = json!({"repository_id":project,"kind":workflow,"question":question,"max_calls":max_calls});
            if workflow == "reflect" {
                request["retain"] = json!(retain);
            }
            let mut job =
                store.enqueue(&session.workspace, &session.capability, &request, &config)?;
            // The same question again after a failure (the key was missing,
            // the provider unreachable) is a new attempt, never the old
            // failure; an answer that completed is still reused.
            for _ in 0..64 {
                if job["replayed"] != true || !["failed", "cancelled"].contains(&s(&job, "state")) {
                    break;
                }
                job = store.retry_job(
                    &session.workspace,
                    &session.capability,
                    &json!({"repository_id":project,"job_id":job["id"]}),
                    &config,
                )?;
            }
            if !human {
                return wait_job(&app.worker, &session, &project, s(&job, "id"), Some(&fresh))
                    .await;
            }
            let answering = crate::terminal::model_state(Some((&store, &session)), &config);
            if let Some(model) = &answering {
                eprintln!("graphicle: asking {} ({})...", model.name, model.model);
            }
            let mut value = wait_job_value(&app.worker, &session, &project, s(&job, "id")).await?;
            fresh.attach(&mut value);
            if value["state"] == "complete" {
                let style = crate::terminal::Style::detect();
                crate::terminal::say(&crate::terminal::with_origin(
                    origin.as_deref(),
                    style,
                    crate::terminal::answer_text(&value, style),
                ))
            } else {
                Err(Error::bad(crate::terminal::job_failure(
                    &value,
                    answering.as_ref(),
                )))
            }
        }
        Command::Run {
            kind,
            project,
            arguments: path,
            wait,
            max_calls,
        } => {
            let session = local::session(&store, false)?;
            let project = local::project(&store, &session, project.as_deref())?;
            let mut args = arguments(path)?;
            args["repository_id"] = json!(project);
            args["kind"] = json!(kind);
            args["max_calls"] = json!(max_calls);
            if wait {
                // As `ask`, the waiting projection first.
                local::build_graph(&store, &session, &project, true)?;
            }
            let job = store.enqueue(&session.workspace, &session.capability, &args, &config)?;
            if wait {
                wait_job(&app.worker, &session, &project, s(&job, "id"), None).await
            } else {
                print(&job)
            }
        }
        Command::Call {
            operation,
            project,
            arguments: path,
        } => {
            let session = local::session(&store, false)?;
            let mut args = arguments(path)?;
            // `call` sends any operation: `--project` is
            // the project an id, a key or a folder names, else the value as
            // given, which the operation checks itself (`register`,
            // `build.info` and the other workspace operations ignore it).
            // Without it: this folder's project, else the saved default,
            // else no `repository_id` at all.
            let project = match project {
                // A value that is not an id, a key or a synced folder goes
                // as given, except an existing path: its resolution error
                // (which lists the projects to name instead) is the answer,
                // not "Repository not found" for the path used as an id.
                Some(value) => Some(match local::project(&store, &session, Some(&value)) {
                    Ok(id) => id,
                    Err(error) if std::path::Path::new(&value).exists() => return Err(error),
                    Err(_) => value,
                }),
                None => local::find(&store, &session)?.map(|resolved| resolved.id),
            };
            if let Some(project) = project {
                args["repository_id"] = json!(project);
            }
            let value = api::command(
                &app,
                &session.workspace,
                &session.capability,
                &operation,
                &args,
            )?;
            let printed = serde_json::to_string_pretty(&value)?;
            crate::terminal::say(&printed)?;
            // A metered operation is counted (`crate::metering::meter`).
            crate::metering::served_locally(
                &store,
                &session.workspace,
                &session.capability,
                args["repository_id"].as_str().unwrap_or(""),
                &operation,
                &printed,
            );
            Ok(())
        }
        Command::ConfigExample
        | Command::Help { .. }
        | Command::Config { .. }
        | Command::Usage { .. }
        | Command::Doctor { .. } => unreachable!(),
    }
}
/// `graphicle sessions …`: capture, forget and browse agent sessions.
fn sessions(store: &Store, action: SessionsAction) -> Result<()> {
    use crate::capture::Client;
    let session = local::session(store, false)?;
    match action {
        SessionsAction::Import {
            client,
            path,
            since_hours,
            project,
            limit,
            upgrade,
            folder,
        } => {
            // An explicit --project (an id, a key or a folder) takes every
            // transcript; without it each goes to its own folder's project.
            let project = project
                .map(|value| local::project(store, &session, Some(&value)))
                .transpose()?;
            let client = Client::parse(&client)?;
            print(&import_sessions(
                store,
                &session,
                client,
                path,
                since_hours,
                project,
                limit,
                upgrade,
                folder,
            )?)
        }
        SessionsAction::Forget {
            client,
            session_id,
            include_unproven,
            project,
        } => {
            let project = local::project(store, &session, project.as_deref())?;
            print(&store.forget_session(
                &session.workspace,
                &session.capability,
                &json!({"repository_id":project,"client":client,"session_id":session_id,"include_unproven":include_unproven}),
            )?)
        }
        SessionsAction::Timeline {
            session_id,
            anchor,
            before,
            after,
            project,
        } => {
            let project = local::project(store, &session, project.as_deref())?;
            print(&store.session_timeline(
                &session.workspace,
                &session.capability,
                &json!({"repository_id":project,"session_id":session_id,"anchor_source_id":anchor,"before":before,"after":after}),
            )?)
        }
        SessionsAction::Context { project } => {
            let project = local::project(store, &session, project.as_deref())?;
            let text =
                store.session_start_context(&session.workspace, &session.capability, &project)?;
            crate::printing::machine(&text)
        }
    }
}

/// What importing one transcript file did.
enum Imported {
    Captured(Value),
    Unparsed,
    Empty,
    OutsideProjects,
}

/// Import one transcript into `project`, else into the synced project that
/// contains its working directory (`targets` caches that lookup).
fn import_transcript(
    store: &Store,
    session: &local::Session,
    client: crate::capture::Client,
    transcript: &crate::capture::Transcript,
    project: Option<&str>,
    folder: Option<&std::path::Path>,
    targets: &mut std::collections::BTreeMap<String, Option<String>>,
) -> Result<Imported> {
    let Some(mut parsed) = transcript.read(client)? else {
        return Ok(Imported::Unparsed);
    };
    if client == crate::capture::Client::Cursor && parsed.cwd.is_none() {
        parsed.cwd = crate::capture::cursor::folder_of(store, session, &transcript.path, folder)?
            .map(|folder| folder.to_string_lossy().into_owned());
    }
    let target = match (project, &parsed.cwd) {
        (Some(project), _) => Some(project.to_string()),
        (None, Some(cwd)) => {
            if !targets.contains_key(cwd) {
                let found =
                    crate::capture::project_for_cwd(store, session, std::path::Path::new(cwd))?;
                targets.insert(cwd.clone(), found);
            }
            targets[cwd].clone()
        }
        (None, None) => None,
    };
    let Some(target) = target else {
        return Ok(match parsed.turns.is_empty() {
            true => Imported::Empty,
            false => Imported::OutsideProjects,
        });
    };
    if parsed.turns.is_empty()
        && !store.has_waiting_turns(
            &session.workspace,
            &session.capability,
            &target,
            client,
            &parsed,
        )?
    {
        return Ok(Imported::Empty);
    }
    Ok(Imported::Captured(store.capture_session(
        &session.workspace,
        &session.capability,
        &target,
        client,
        &parsed,
    )?))
}

/// Read the client's own transcripts of the sessions that earlier releases
/// captured into `project` and that still hold turns by number, once per
/// project. A session whose transcript is gone, or cannot be read, stays.
fn upgrade_stored_turns(
    store: &Store,
    session: &local::Session,
    client: crate::capture::Client,
    project: &str,
) -> Result<()> {
    let (workspace, token) = (&session.workspace, &session.capability);
    let waiting = store.take_turn_upgrade(workspace, token, project, client)?;
    if waiting.is_empty() {
        return Ok(());
    }
    let mut failed = false;
    if let Some(root) = crate::capture::default_root(client) {
        for file in crate::capture::transcripts(client, &root, None, usize::MAX) {
            // The session's id is in the path: the file's name (at its end
            // for Codex), or its folder's for Muse Code.
            let path = file.to_string_lossy();
            let file = crate::capture::Transcript {
                path: file.clone(),
                session: None,
            };
            if waiting.iter().any(|id| path.contains(id.as_str())) {
                failed |= import_transcript(
                    store,
                    session,
                    client,
                    &file,
                    Some(project),
                    None,
                    &mut std::collections::BTreeMap::new(),
                )
                .is_err();
            }
        }
    }
    // After a failure, such as no room for the backup, another day.
    if failed {
        return Ok(());
    }
    store.turn_upgrade_done(workspace, token, project, client)
}

#[allow(clippy::too_many_arguments)]
fn import_sessions(
    store: &Store,
    session: &local::Session,
    client: crate::capture::Client,
    path: Option<PathBuf>,
    since_hours: Option<u64>,
    project: Option<String>,
    limit: usize,
    upgrade: bool,
    folder: Option<PathBuf>,
) -> Result<Value> {
    use crate::capture;
    let root = match path {
        Some(path) => path,
        None => capture::default_root(client)
            .ok_or_else(|| Error::bad("Home directory unavailable; pass --path"))?,
    };
    let since = since_hours.map(|hours| {
        std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(hours.saturating_mul(3600)))
            .unwrap_or(std::time::UNIX_EPOCH)
    });
    let files = capture::sessions_in(client, &root, since, limit)?;
    let mut targets = std::collections::BTreeMap::new();
    let (mut sessions, mut turns, mut outside, mut unparsed, mut empty) = (0, 0, 0, 0, 0);
    // Turns earlier releases stored by number, given their lasting ids.
    let mut upgraded = std::collections::BTreeMap::<&str, u64>::new();
    let mut backup = Value::Null;
    let mut captured = Vec::new();
    let mut errors = Vec::new();
    for file in &files {
        match import_transcript(
            store,
            session,
            client,
            file,
            project.as_deref(),
            folder.as_deref(),
            &mut targets,
        ) {
            Ok(Imported::Captured(value)) => {
                sessions += 1;
                turns += value["imported"].as_u64().unwrap_or(0);
                if value["upgraded"].is_object() {
                    for key in ["moved", "removed", "kept", "waiting"] {
                        *upgraded.entry(key).or_default() +=
                            value["upgraded"][key].as_u64().unwrap_or(0);
                    }
                    backup = value["upgraded"]["backup"].clone();
                }
                let notable = value["imported"].as_u64().unwrap_or(0) > 0
                    || value["upgraded"].is_object()
                    || value["session_forgotten"] == true
                    || value["paused"] == true;
                if notable && captured.len() < 100 {
                    captured.push(value);
                }
            }
            Ok(Imported::Unparsed) => unparsed += 1,
            Ok(Imported::Empty) => empty += 1,
            Ok(Imported::OutsideProjects) => outside += 1,
            Err(error) => {
                if errors.len() < 10 {
                    errors.push(json!({"path":file.path,"error":error.message}));
                }
            }
        }
    }
    if upgrade {
        for project in project.iter().chain(targets.values().flatten()) {
            upgrade_stored_turns(store, session, client, project)?;
        }
    }
    let mut report = json!({"client":client.as_str(),"transcripts":files.len(),"sessions":sessions,"turns_imported":turns,
        "skipped_outside_synced_projects":outside,"skipped_unparsed":unparsed,"skipped_without_completed_turns":empty,
        "failed":errors.len(),"errors":errors,"captured":captured});
    if !upgraded.is_empty() {
        report["upgraded"] = json!(upgraded);
        report["upgraded"]["backup"] = backup;
    }
    Ok(report)
}

/// Client lifecycle hook. It never blocks or fails the client: the session
/// start context has 2.5 seconds, imports run in a detached process, every
/// error is dropped and the exit code is 0.
fn hook(
    directory: &std::path::Path,
    client: &str,
    event: &str,
    pack_tokens: Option<u64>,
    project: Option<&str>,
) {
    use std::io::Read;
    let Ok(client) = crate::capture::Client::parse(client) else {
        return;
    };
    let muse = client == crate::capture::Client::Muse;
    // A data folder that is gone stays gone: `graphicle setup` makes a new
    // one (doctor reports the hooks that point at it).
    if !crate::db::Database::exists(directory) {
        return;
    }
    let mut input = Vec::new();
    if std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .is_err()
        || input.len() > 1024 * 1024
    {
        return;
    }
    let payload: Value = serde_json::from_slice(&input).unwrap_or(Value::Null);
    let event: String = event
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    // Muse Code's session map: at most SESSION_PACK_MAX tokens.
    let pack_tokens = pack_tokens
        .unwrap_or(crate::muse_code::SESSION_PACK_TOKENS)
        .min(crate::muse_code::SESSION_PACK_MAX);
    match event.as_str() {
        // The detached build of a Muse Code session's map
        // (`crate::muse_code::session_pack`).
        "pack" if muse => {
            if crate::db::read_only() {
                return;
            }
            if let (Some(project), Ok(store)) = (project, Store::open(directory)) {
                let _ = crate::muse_code::build_pack(&store, project, pack_tokens);
            }
        }
        "sessionstart" => {
            // A resumed Claude Code or Muse Code conversation still holds
            // the context its own start added (claude-mem #4423).
            if (client == crate::capture::Client::ClaudeCode || muse)
                && payload["source"] == "resume"
            {
                return;
            }
            let Some(cwd) = payload["cwd"]
                .as_str()
                .map(PathBuf::from)
                .or_else(|| std::env::current_dir().ok())
            else {
                return;
            };
            let directory = directory.to_path_buf();
            let compacted = client == crate::capture::Client::ClaudeCode
                && payload["source"] == "compact"
                && crate::session_memory::settings(&directory).after_compaction;
            let started = payload.clone();
            let (sender, receiver) = std::sync::mpsc::channel();
            // The agent's session, for metering: a digest of its id.
            let agent_session = payload["session_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(|id| crate::metering::session_label(client.as_str(), id))
                .unwrap_or_default();
            // A plain thread: returning from main does not wait for it.
            std::thread::spawn(move || {
                let context = (|| -> Result<Option<(String, Store, crate::metering::Call)>> {
                    let store = Store::open(directory.clone())?;
                    let session = local::session(&store, false)?;
                    let Some(project) = crate::capture::project_for_cwd(&store, &session, &cwd)?
                    else {
                        return Ok(None);
                    };
                    // The context starts with the line on when to use
                    // Graphicle (crate::agent_instructions::SESSION_ROUTING),
                    // so every session in a project gets it; an empty one
                    // would print nothing.
                    let mut context = store.session_start_context(
                        &session.workspace,
                        &session.capability,
                        &project,
                    )?;
                    if compacted
                        && let Some(root) = crate::capture::default_root(client)
                        && let Some(note) =
                            crate::session_memory::compaction_note_in(&root, &started)
                    {
                        context.push_str(&note);
                    }
                    if context.is_empty() {
                        return Ok(None);
                    }
                    // Muse Code's session starts with the repository's map
                    // first: the same bytes for every session at a commit,
                    // so the prompt cache serves it across sessions too.
                    // Muse Code reads none of a hook's output past its
                    // limit, so the map and the memory are kept within it.
                    if muse {
                        let map = crate::muse_code::session_pack(&directory, &project, pack_tokens);
                        context = crate::muse_code::session_start(map.as_deref(), &context);
                        if context.is_empty() {
                            return Ok(None);
                        }
                    }
                    let credential =
                        crate::metering::principal(&store, &session.workspace, &session.capability)
                            .map(|principal| principal.credential)
                            .unwrap_or_default();
                    let call = crate::metering::Call {
                        workspace: session.workspace,
                        repository: project,
                        credential,
                        session: agent_session,
                        channel: crate::metering::Channel::Hook,
                        kind: "session_start".into(),
                    };
                    Ok(Some((context, store, call)))
                })();
                let _ = sender.send(context);
            });
            if let Ok(Ok(Some((context, store, call)))) =
                receiver.recv_timeout(std::time::Duration::from_millis(2500))
            {
                use std::io::Write;
                let output = crate::muse_code::start_output(&context);
                if writeln!(std::io::stdout(), "{output}").is_ok()
                    && !call.credential.is_empty()
                    && !crate::db::read_only()
                {
                    // Served: written when the program ends (`main_with`).
                    crate::metering::record(&store, &call, crate::metering::tokens(&context));
                }
            }
        }
        "stop" | "sessionend" | "precompact" => {
            if crate::db::read_only() {
                return;
            }
            // Muse Code names its session log by the session's id; other clients
            // must also stay inside their own transcript root without symlinks/FIFOs.
            let confine = |given: PathBuf| {
                let root = crate::capture::default_root(client)?;
                crate::agent_files::ensure_within_root(&root, &given, false).ok()
            };
            let transcript = if muse {
                crate::muse_code::session_log(&payload)
            } else if client == crate::capture::Client::Cursor {
                crate::capture::cursor::hook_transcript(&payload).and_then(confine)
            } else {
                payload["transcript_path"]
                    .as_str()
                    .map(PathBuf::from)
                    .and_then(confine)
            };
            let Some(transcript) = transcript else {
                return;
            };
            if transcript.extension().is_none_or(|e| e != "jsonl")
                || !std::fs::symlink_metadata(&transcript).is_ok_and(|meta| meta.is_file())
            {
                return;
            }
            let cursor_folder = if client == crate::capture::Client::Cursor {
                crate::capture::cursor::hook_folder(&payload, &transcript)
            } else {
                None
            };
            let explicit_cwd = payload["cwd"]
                .as_str()
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("CLAUDE_PROJECT_DIR").map(PathBuf::from));
            let hook_project = if let Some(cwd) = explicit_cwd.or_else(|| cursor_folder.clone()) {
                let resolved = (|| {
                    let store = Store::open(directory).ok()?;
                    let session = local::session(&store, false).ok()?;
                    crate::capture::project_for_cwd(&store, &session, &cwd)
                        .ok()
                        .flatten()
                })();
                if resolved.is_none() {
                    return;
                }
                resolved
            } else {
                None
            };
            let Ok(executable) = std::env::current_exe() else {
                return;
            };
            let mut command = std::process::Command::new(executable);
            command
                .arg("--data-dir")
                .arg(directory)
                .args(["sessions", "import", "--client", client.as_str()])
                .arg("--upgrade");
            if let Some(hook_project) = &hook_project {
                command.args(["--project", hook_project]);
            }
            command.arg("--path").arg(&transcript);
            if let Some(folder) = cursor_folder {
                command.arg("--folder").arg(folder);
            }
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            crate::db::pass_read_only(&mut command, crate::db::read_only());
            // Its own process group: a client ending the hook's group on
            // timeout does not stop the import.
            let _ = crate::platform::spawn_detached(&mut command);
        }
        // The prompt hook of `setup --prompt-context` (crate::prompt_hook),
        // and of Muse Code's plugin.
        "promptcontext" => crate::prompt_hook::run(directory, &payload),
        // Before a file is edited (crate::session_memory).
        "beforeedit" => {
            use std::io::Write;
            if let Some(output) = crate::session_memory::before_edit(directory, &payload) {
                let _ = writeln!(std::io::stdout(), "{output}");
            }
        }
        // Muse Code's plugin, after a batch of tool calls.
        "toolbatch" if muse => {
            if crate::db::read_only() {
                return;
            }
            use std::io::Write;
            if let Some(output) = crate::muse_code::tool_batch_output(directory, &payload) {
                let _ = writeln!(std::io::stdout(), "{output}");
            }
        }
        // The guard hooks of `connect --graph`.
        "guardsearch" | "guardread" => {
            if crate::db::read_only() {
                return;
            }
            use std::io::Write;
            let kind = if event == "guardsearch" {
                "search"
            } else {
                "read"
            };
            match crate::agent_setup::guard(directory, kind, &payload) {
                crate::agent_setup::Guard::Nudge(output) => {
                    let _ = writeln!(std::io::stdout(), "{output}");
                }
                crate::agent_setup::Guard::Engine => engine_guard(kind, &input),
                crate::agent_setup::Guard::Quiet => {}
            }
        }
        _ => {}
    }
}
fn resolve_queue_password(
    queue: &crate::distributed::Queue,
    config: &model::Config,
    profile: &model::Profile,
) -> Result<String> {
    if let Ok(dedicated) = std::env::var("GRAPHICLE_REDIS_PASSWORD")
        && !dedicated.is_empty()
        && (queue.credential_ref.is_empty() || queue.credential_ref == "GRAPHICLE_REDIS_PASSWORD")
    {
        return Ok(dedicated);
    }
    let reference = queue.credential_ref.as_str();
    let valid_env_name = !reference.is_empty()
        && reference.len() <= 128
        && reference
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && !reference.as_bytes()[0].is_ascii_digit();
    if !valid_env_name {
        return Err(Error::bad(
            "Worker queue credential environment variable is unavailable",
        ));
    }
    let forbidden_envs: std::collections::BTreeSet<String> = crate::fix::Scrub::of(config)
        .remove
        .into_iter()
        .chain(crate::platform::STORE_ENV.iter().map(|s| (*s).to_string()))
        .chain(profile.key_env.iter().cloned())
        .chain(
            [
                "GRAPHICLE_VAULT_KEY",
                "DATABASE_URL",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
                "GITHUB_TOKEN",
                "GH_TOKEN",
                "VAULT_TOKEN",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .collect();
    if forbidden_envs.contains(reference)
        || reference.ends_with("_API_KEY")
        || reference.ends_with("_SECRET")
        || reference.ends_with("_SECRET_KEY")
    {
        return Err(Error::bad(
            "Queue credential_ref must name a dedicated queue password variable (such as GRAPHICLE_REDIS_PASSWORD), not a store or provider secret",
        ));
    }
    std::env::var(reference)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::bad("Worker queue credential environment variable is unavailable"))
}

/// The graph engine's own guard (`graphicle-graph hook-guard <kind>`, found
/// as `graphicle graph` finds the engine) on the hook's input, its output
/// passed on unchanged; nothing when the engine is missing or fails.
fn engine_guard(kind: &str, input: &[u8]) {
    use std::io::{Read, Write};
    let program = std::env::current_exe().ok();
    let Some(engine) =
        crate::graph_command::locate(program.as_deref(), std::env::var_os("PATH").as_deref())
    else {
        return;
    };
    let Ok(mut child) = crate::platform::program(engine)
        .args(["hook-guard", kind])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let writer = child.stdin.take().map(|mut stdin| {
        let payload = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&payload);
        })
    });
    const MAX_GUARD_STDOUT: u64 = 256 * 1024;
    let reader = child.stdout.take().map(|stdout| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stdout.take(MAX_GUARD_STDOUT + 1).read_to_end(&mut out);
            ((out.len() as u64) <= MAX_GUARD_STDOUT).then_some(out)
        })
    });
    let started = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(5);
    let succeeded = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    if let Some(handle) = writer {
        let _ = handle.join();
    }
    if let Some(handle) = reader
        && let Ok(Some(bytes)) = handle.join()
        && succeeded
    {
        let _ = std::io::stdout().write_all(&bytes);
    }
}
async fn wait_job(
    worker: &Worker,
    session: &local::Session,
    project: &str,
    id: &str,
    fresh: Option<&crate::fresh::Outcome>,
) -> Result<()> {
    let mut value = wait_job_value(worker, session, project, id).await?;
    if let Some(fresh) = fresh {
        fresh.attach(&mut value);
    }
    print(&value)?;
    if value["state"] == "complete" {
        Ok(())
    } else {
        let model = crate::terminal::model_state(Some((&worker.store, session)), &worker.config);
        Err(Error::bad(format!(
            "Workflow did not complete: {}",
            crate::terminal::job_failure(&value, model.as_ref())
        )))
    }
}
async fn wait_job_value(
    worker: &Worker,
    session: &local::Session,
    project: &str,
    id: &str,
) -> Result<Value> {
    // The workspace whose links this process made while it waited.
    let mut linked = None;
    loop {
        let value = worker.store.job_status(
            &session.workspace,
            &session.capability,
            &json!({"repository_id":project,"job_id":id}),
        )?;
        if !["queued", "retry", "running"].contains(&s(&value, "state")) {
            if let Some(workspace) = linked
                && let Err(error) = worker.link_what_waits(workspace).await
            {
                eprintln!(
                    "graphicle: a later change was not linked: {}",
                    error.message
                );
            }
            return Ok(value);
        }
        let (worked, workspace) = worker.once_linking().await?;
        linked = workspace.or(linked);
        if !worked {
            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
        }
    }
}
const WORKER_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

async fn worker_loop(
    worker: Worker,
    left: &'static [&'static str],
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    loop {
        if *shutdown.borrow() {
            break;
        }
        // Drain ready work back to back; when idle, wait for a newly queued
        // job or the next poll (retries, schedules and other processes).
        match worker.once_except(left).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => eprintln!("graphicle worker: {}", error.message),
        }
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            _ = worker.store.wake.notified() => {}
            _ = shutdown.changed() => break,
        }
    }
    Ok(())
}

async fn maintenance_loop(
    worker: Worker,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let client = crate::model::client_with_timeout(std::time::Duration::from_secs(30))?;
    let mut last_schedule = std::time::Instant::now() - std::time::Duration::from_secs(60);
    loop {
        if *shutdown.borrow() {
            break;
        }
        if last_schedule.elapsed() >= std::time::Duration::from_secs(60) {
            let store = worker.store.clone();
            let config = worker.config.clone();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                if let Err(error) = store.schedule_connectors() {
                    eprintln!("graphicle source scheduler: {}", error.message);
                }
                if let Err(error) = store.auto_observe(&config, None) {
                    eprintln!("graphicle observation scheduler: {}", error.message);
                }
            })
            .await
            {
                eprintln!("graphicle maintenance scheduler: {error}");
            }
            last_schedule = std::time::Instant::now();
        }
        if *shutdown.borrow() {
            break;
        }
        match crate::projection::once(&worker.store, &client).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(error) => eprintln!("graphicle projection cleanup: {}", error.message),
        }
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
            _ = shutdown.changed() => break,
        }
    }
    Ok(())
}

async fn join_with_grace(
    handles: Vec<tokio::task::JoinHandle<Result<()>>>,
    grace: std::time::Duration,
) {
    let deadline = tokio::time::Instant::now() + grace;
    for mut handle in handles {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || tokio::time::timeout(remaining, &mut handle).await.is_err() {
            handle.abort();
            let _ = handle.await;
        }
    }
}
const NO_WORKER_ENV: &str = "GRAPHICLE_NO_WORKER";
const NO_LINK_DRAIN_ENV: &str = "GRAPHICLE_NO_LINK_DRAIN";

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

struct ServeOptions {
    listen: IpAddr,
    port: u16,
    open: bool,
    no_worker: bool,
    learning: bool,
    work_state: bool,
    mcp: api::McpOptions,
    public_origin: Option<String>,
    jobs: crate::serve_jobs::ServeJobs,
    session: Option<local::Session>,
}
/// Host values the local server accepts for `address`. The socket always
/// prints its port. HTTP clients omit port 80, so that form is accepted too.
fn serve_hosts(address: SocketAddr) -> Vec<String> {
    let port = address.port();
    let mut hosts = vec![address.to_string(), format!("localhost:{port}")];
    if port == 80 {
        hosts.push(match address.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        });
        hosts.push("localhost".to_string());
    }
    hosts
}

async fn serve(store: Store, config: model::Config, options: ServeOptions) -> Result<()> {
    let ServeOptions {
        listen,
        port,
        open,
        no_worker,
        learning,
        work_state,
        mcp,
        public_origin,
        jobs,
        session,
    } = options;

    if let Some(name) = unread_environment(&crate::extension::installed().environment(), |name| {
        std::env::var_os(name).is_some()
    }) {
        return Err(Error::bad(format!(
            "{name} configures a feature that is not part of Graphicle Core, and this program does not read it; unset it"
        )));
    }
    if !listen.is_loopback() {
        return Err(Error::bad(
            "Bind this local app to loopback; use an authenticated reverse proxy for remote access",
        ));
    }
    let address = SocketAddr::new(listen, port);
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| crate::terminal::bind_error(port, error))?;
    let actual = listener.local_addr()?;
    let hosts = serve_hosts(actual);
    let mut app = App::new(store, config, hosts)?;
    if let Some(origin) = public_origin {
        app = app.hosted(&origin)?;
        // For the whole process: its background workers and tasks check the
        // addresses workspaces supplied as its requests do.
        model::set_hosted_mode(true);
    }
    // `graphicle open` reuses this server only when it proves it holds
    // this secret, which the data folder's `server.json` keeps. Read-only
    // servers never write `server.json` into the data folder.
    let secret = format!("{}{}", crate::id(), crate::id());
    app.instance_secret = Some(std::sync::Arc::new(secret.clone()));
    app.address = Some(actual);
    let directory = app.worker.store.directory.to_path_buf();
    let recorded = if crate::db::read_only() {
        false
    } else if let Err(error) = crate::terminal::record_server(&directory, actual.port(), &secret) {
        eprintln!("graphicle: could not record the server ({})", error.message);
        false
    } else {
        true
    };
    let mut extension_context = ServeContext {
        store: &app.worker.store,
        public_origin: app.public_origin.as_deref(),
        background: Vec::new(),
    };
    crate::extension::installed().serve(&mut extension_context)?;
    let extension_tasks = extension_context.background;
    app.mcp_learning = learning;
    app.mcp_work_state = work_state;
    app.mcp = mcp;
    app.jobs = jobs;
    // Install handlers before announcing readiness. A service manager can send
    // SIGTERM immediately after that announcement, before Axum polls its future.
    let signal = shutdown_signal()?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let signal_tx = shutdown_tx.clone();
    let signal_task = tokio::spawn(async move {
        signal.await;
        let _ = signal_tx.send(true);
    });
    let mut axum_rx = shutdown_rx.clone();
    let axum_shutdown = async move {
        let _ = axum_rx.wait_for(|&stopped| stopped).await;
    };
    let url = format!("http://{actual}");
    eprintln!("Graphicle is ready at {url}");
    if open && let Some(session) = session {
        let ticket = app.browser_ticket(json!({"workspace":session.workspace,"capability":session.capability,"project":session.project}))?;
        // A browser when one can start; else the address.
        crate::terminal::show_url_in(
            app.worker.store.directory.as_path(),
            &format!("{url}/#session={ticket}"),
        )?;
        eprintln!("graphicle: the app runs here until you press Ctrl-C");
    }
    let mut workers = Vec::new();
    if !no_worker && jobs != crate::serve_jobs::ServeJobs::None {
        workers.push(tokio::spawn(maintenance_loop(
            app.worker.clone(),
            shutdown_rx.clone(),
        )));
        for _ in 0..app.worker.config.worker_concurrency {
            workers.push(tokio::spawn(worker_loop(
                app.worker.clone(),
                jobs.left(),
                shutdown_rx.clone(),
            )));
        }
    }
    let mut background = Vec::new();
    if !no_worker && let Some(line) = jobs.starting() {
        eprintln!("{line}");
        crate::fresh::leave_background_builds();
        let store = app.worker.store.clone();
        background.push(tokio::spawn(crate::serve_jobs::watch(store, jobs)));
    }
    for task in extension_tasks {
        background.push(tokio::spawn(task));
    }
    let service = api::router(app).into_make_service_with_connect_info::<SocketAddr>();
    let result = axum::serve(listener, service)
        .with_graceful_shutdown(axum_shutdown)
        .await;
    let _ = shutdown_tx.send(true);
    signal_task.abort();
    join_with_grace(workers, WORKER_SHUTDOWN_GRACE).await;
    for task in background {
        task.abort();
    }
    if recorded {
        crate::terminal::forget_server(&directory, &secret);
    }
    crate::local::remove_all_browser_handoffs(&directory);
    result.map_err(Error::from)
}

/// The folder `graphicle sync` without PATH syncs: the registered folder of
/// the project this folder is in (a subfolder of a set-up project syncs
/// that project), else this folder. With `--project`, this folder.
fn enclosing_folder(store: &Store, session: &local::Session, requested: Option<&str>) -> PathBuf {
    if requested.is_none()
        && let Ok(Some(found)) = local::find(store, session)
        && found.source == "folder"
        && let Some(folder) = found.folder
    {
        return folder;
    }
    PathBuf::from(".")
}
/// The largest MCP message `graphicle mcp` reads from standard input.
const MCP_MESSAGE_LIMIT: u64 = 16 * 1024 * 1024;

/// Standard input's lines, each with its newline and at most `limit` + 1
/// bytes (a longer one is cut there), read on a thread of its own; an empty
/// line is the end of the input. A read that waits for input cannot be
/// cancelled: on tokio's blocking pool it would keep the runtime, and so the
/// process, from ending after a signal. This thread does
/// not: it ends with the process.
fn stdin_lines(limit: u64) -> tokio::sync::mpsc::Receiver<std::io::Result<Vec<u8>>> {
    let (lines, receiver) = tokio::sync::mpsc::channel(1);
    std::thread::spawn(move || {
        use std::io::{BufRead, Read};
        let mut input = std::io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let read = (&mut input).take(limit + 1).read_until(b'\n', &mut line);
            let last = !matches!(read, Ok(size) if size > 0);
            if lines.blocking_send(read.map(|_| line)).is_err() || last {
                break;
            }
        }
    });
    receiver
}
fn shutdown_signal() -> Result<impl std::future::Future<Output = ()>> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut interrupt =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        Ok(async move {
            tokio::select! {
                _ = interrupt.recv() => {},
                _ = terminate.recv() => {},
            }
        })
    }
    #[cfg(not(unix))]
    {
        Ok(async {
            let _ = tokio::signal::ctrl_c().await;
        })
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use clap::Parser;

    #[test]
    fn pack_rejects_invalid_bytes_per_token_and_accepts_boundaries() {
        let mut accepted = Vec::new();
        for value in ["NaN", "inf", "-inf", "0.5", "17"] {
            if super::Cli::try_parse_from([
                "graphicle",
                "pack",
                &format!("--bytes-per-token={value}"),
            ])
            .is_ok()
            {
                accepted.push(value);
            }
        }
        for value in ["1", "16"] {
            assert!(
                super::Cli::try_parse_from([
                    "graphicle",
                    "pack",
                    &format!("--bytes-per-token={value}")
                ])
                .is_ok(),
                "rejected {value}"
            );
        }
        assert!(accepted.is_empty(), "accepted {accepted:?}");
    }

    #[test]
    fn sessions_import_rejects_out_of_range_limits_and_accepts_boundaries() {
        for value in ["0", "100001"] {
            let Err(err) = super::Cli::try_parse_from([
                "graphicle",
                "sessions",
                "import",
                "--client",
                "codex",
                "--limit",
                value,
            ]) else {
                panic!("accepted {value}");
            };
            assert!(err.to_string().contains("1..=100000"), "{err}");
        }

        let parsed_limit = |args: &[&str]| {
            let cli = super::Cli::try_parse_from(args).unwrap();
            let Some(super::Command::Sessions {
                action: super::SessionsAction::Import { limit, .. },
            }) = cli.command
            else {
                panic!("did not parse sessions import");
            };
            limit
        };
        for value in ["1", "100000"] {
            assert_eq!(
                parsed_limit(&[
                    "graphicle",
                    "sessions",
                    "import",
                    "--client",
                    "codex",
                    "--limit",
                    value,
                ]),
                value.parse::<usize>().unwrap()
            );
        }
        assert_eq!(
            parsed_limit(&["graphicle", "sessions", "import", "--client", "codex"]),
            2000
        );
    }

    #[test]
    fn commands_reject_invalid_prefix_share_and_accept_boundaries() {
        let commands: &[&[&str]] = &[
            &["pack"],
            &["ask", "question", "--pack"],
            &["plan", "request"],
            &["review"],
            &["fix", "issue"],
        ];
        let mut accepted = Vec::new();
        for command in commands {
            for value in ["NaN", "inf", "-inf", "0.05", "1.5"] {
                let flag = format!("--prefix-share={value}");
                let args = ["graphicle"]
                    .into_iter()
                    .chain(command.iter().copied())
                    .chain([flag.as_str()]);
                if super::Cli::try_parse_from(args).is_ok() {
                    accepted.push(format!("{command:?} {value}"));
                }
            }
            for value in ["0.1", "1"] {
                let flag = format!("--prefix-share={value}");
                let args = ["graphicle"]
                    .into_iter()
                    .chain(command.iter().copied())
                    .chain([flag.as_str()]);
                assert!(
                    super::Cli::try_parse_from(args).is_ok(),
                    "{command:?} rejected {value}"
                );
            }
        }
        assert!(accepted.is_empty(), "accepted {accepted:?}");
    }

    #[test]
    fn commands_reject_invalid_max_cost_and_accept_positive_finite_values() {
        let commands: &[&[&str]] = &[
            &["see", "task", "--driver", "true"],
            &["wiki", "build"],
            &["wiki", "update"],
            &["wiki", "check"],
            &["wiki", "hook", "on"],
        ];
        let mut accepted = Vec::new();
        for command in commands {
            for value in [
                "NaN", "inf", "-inf", "0", "-0", "-1", "1e309", "abc", "", " 1",
            ] {
                let flag = format!("--max-cost={value}");
                let args = ["graphicle"]
                    .into_iter()
                    .chain(command.iter().copied())
                    .chain([flag.as_str()]);
                if super::Cli::try_parse_from(args).is_ok() {
                    accepted.push(format!("{command:?} {value}"));
                }
            }
            for value in ["0.000001", "1"] {
                let flag = format!("--max-cost={value}");
                let args = ["graphicle"]
                    .into_iter()
                    .chain(command.iter().copied())
                    .chain([flag.as_str()]);
                assert!(
                    super::Cli::try_parse_from(args).is_ok(),
                    "{command:?} rejected {value}"
                );
            }
        }
        let invalid: &[&[&str]] = &[
            &[
                "graphicle",
                "see",
                "task",
                "--driver",
                "true",
                "--max-cost=0",
            ],
            &["graphicle", "wiki", "build", "--max-cost=abc"],
        ];
        for args in invalid {
            let Err(err) = super::Cli::try_parse_from(*args) else {
                panic!("accepted {args:?}");
            };
            let err = err.to_string();
            assert!(
                err.contains("--max-cost must be a positive number of US dollars"),
                "{err}"
            );
        }
        assert!(accepted.is_empty(), "accepted {accepted:?}");
    }

    /// Browsers and curl omit the port when it is the default for http, so
    /// `graphicle serve --port 80` must accept Host without `:80`.
    #[test]
    fn the_default_http_port_allows_the_host_header_without_a_port() {
        let v4: SocketAddr = "127.0.0.1:80".parse().unwrap();
        let hosts = super::serve_hosts(v4);
        assert!(hosts.contains(&"127.0.0.1:80".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"localhost:80".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"127.0.0.1".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"localhost".to_string()), "{hosts:?}");

        let v6: SocketAddr = "[::1]:80".parse().unwrap();
        let hosts = super::serve_hosts(v6);
        assert!(hosts.contains(&"[::1]:80".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"[::1]".to_string()), "{hosts:?}");
        assert!(hosts.contains(&"localhost".to_string()), "{hosts:?}");

        let usual: SocketAddr = "127.0.0.1:8854".parse().unwrap();
        assert_eq!(
            super::serve_hosts(usual),
            vec!["127.0.0.1:8854".to_string(), "localhost:8854".to_string()]
        );
    }

    #[test]
    fn serving_refuses_pro_configuration_no_extension_reads() {
        let billing = |name: &str| name == "GRAPHICLE_BILLING_CONFIG";
        assert_eq!(
            super::unread_environment(&[], billing),
            Some("GRAPHICLE_BILLING_CONFIG")
        );
        assert_eq!(
            super::unread_environment(&["GRAPHICLE_BILLING_CONFIG"], billing),
            None
        );
        assert_eq!(super::unread_environment(&[], |_| false), None);
    }
    #[test]
    fn version_names_the_edition() {
        // No extension is installed in this test binary: the Core edition.
        assert_eq!(
            super::interface().render_version(),
            concat!("graphicle ", env!("CARGO_PKG_VERSION"), " (core)\n")
        );
    }

    /// `graphicle --help` lists `graph`, and the subcommand takes every word
    /// after it, options and `--help` included, for the engine.
    #[test]
    fn graph_is_listed_and_passes_its_words_on_unchanged() {
        let help = super::interface().render_help().to_string();
        assert!(
            help.lines()
                .any(|line| line.trim_start().starts_with("graph ")
                    && line.contains("Build, update and query code graphs")),
            "{help}"
        );
        for line in [
            "graphicle graph",
            "graphicle graph --help",
            "graphicle graph update . --force -x",
            "graphicle graph query how does auth work --budget 2000",
        ] {
            let words: Vec<&str> = line.split(' ').collect();
            let cli = super::Cli::try_parse_from(&words).unwrap();
            let Some(super::Command::Graph { args }) = cli.command else {
                panic!("{line}");
            };
            let expected: Vec<std::ffi::OsString> = words[2..].iter().map(Into::into).collect();
            assert_eq!(args, expected, "{line}");
        }
    }
}
