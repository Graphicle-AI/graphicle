// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/cli.py
//! `history` and `update --history` (Graphify 0.9.136): the command line of
//! [`crate::bitemporal`].
use crate::{
    Result,
    bitemporal::{
        History, Ingest, Lookup, Policy, Store, View, git_commit_time, git_head_sha, now_iso,
    },
    cli::{Output, expand, program_text},
    paths,
    python_compat::string,
    serve_text::json_text,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A command line that cannot be read.
const USAGE_ERROR: i32 = 2;
/// A commit or a history that does not answer.
const NO_ANSWER: i32 = 4;

const USAGE: &str = "Usage:
  graphicle-graph history stats [--history PATH]
  graphicle-graph history timeline <node-or-edge-selector> [--history PATH]
  graphicle-graph history as-of <ISO> [--tx ISO] [--out PATH] [--store DB] [--history PATH]
  graphicle-graph history at-commit <sha> [--out PATH] [--store DB] [--history PATH]
  graphicle-graph history cite <selector> [--at-commit SHA | --as-of ISO [--tx ISO]]
                          [--repo PATH] [--context N] [--history PATH]
  graphicle-graph history neighbors <node-id> [--at-commit SHA | --as-of ISO [--tx ISO]]
                          [--store DB] [--history PATH]
  graphicle-graph history export-sqlite <db-path> [--history PATH]
  graphicle-graph history ingest <graph.json> [--valid ISO] [--tx ISO] [--commit SHA]
                          [--policy tx-latest|confidence|valid-latest]
                          [--partial] [--history PATH]";

/// What each subcommand that needs an argument is called with.
fn usage_of(command: &str) -> Option<&'static str> {
    Some(match command {
        "timeline" => "timeline <selector> [--history PATH]",
        "neighbors" => {
            "neighbors <node-id> [--at-commit SHA | --as-of ISO [--tx ISO]] \
             [--store DB] [--history PATH]"
        }
        "export-sqlite" => "export-sqlite <db-path> [--history PATH]",
        "as-of" => "as-of <ISO-time> [--tx ISO] [--out PATH] [--store DB]",
        "at-commit" => "at-commit <sha> [--out PATH] [--store DB]",
        "cite" => {
            "cite <selector> [--at-commit SHA | --as-of ISO [--tx ISO]] \
             [--repo PATH] [--context N] [--history PATH]"
        }
        "ingest" => "ingest <graph.json> [...]",
        _ => return None,
    })
}

/// The options that take a value, and those of them whose value is a path.
const VALUE_OPTIONS: [&str; 11] = [
    "--history",
    "--out",
    "--store",
    "--repo",
    "--tx",
    "--as-of",
    "--at-commit",
    "--context",
    "--policy",
    "--valid",
    "--commit",
];
const PATH_OPTIONS: [&str; 4] = ["--history", "--out", "--store", "--repo"];

/// Takes the first `name` and its value out of `rest`.
fn take(rest: &mut Vec<String>, name: &str) -> std::result::Result<Option<String>, String> {
    let is = |arg: &String| {
        arg.strip_prefix(name)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('='))
    };
    let Some(at) = rest.iter().position(is) else {
        return Ok(None);
    };
    if let Some((_, value)) = rest[at].split_once('=') {
        let value = value.to_owned();
        rest.remove(at);
        return Ok(Some(value));
    }
    if at + 1 >= rest.len() {
        return Err(format!("error: {name} requires a value"));
    }
    Ok(rest.drain(at..at + 2).nth(1))
}

/// The arguments after `history` that are paths; a selector, a commit and a
/// time are text.
pub(crate) fn path_arguments(args: &[String]) -> Vec<String> {
    let Some((command, rest)) = args.split_first() else {
        return vec![];
    };
    let mut rest = rest.to_vec();
    let mut found = vec![];
    for option in VALUE_OPTIONS {
        if let Ok(Some(value)) = take(&mut rest, option)
            && PATH_OPTIONS.contains(&option)
        {
            found.push(value);
        }
    }
    if ["ingest", "export-sqlite"].contains(&command.as_str()) {
        found.extend(rest.into_iter().find(|arg| arg != "--partial"));
    }
    found
}

/// Python's `str()` of a value that may be missing.
fn shown(value: Option<&str>) -> &str {
    value.unwrap_or("None")
}

fn count(graph: &Value, key: &str) -> usize {
    graph[key].as_array().map_or(0, Vec::len)
}

/// The history a command reads or writes: the one named, else the one in the
/// output folder.
struct Place {
    path: PathBuf,
    named: bool,
}

impl Place {
    fn load(&self) -> Result<History> {
        History::load(&self.path)
    }

    fn save(&self, history: &History) -> Result<()> {
        if self.named {
            history.save(&self.path)
        } else {
            history.save_in_output(&self.path)
        }
    }
}

/// `result`, or `None` with the reason printed when the commit asked for, or
/// the history, does not answer (upstream's `KeyError` and `ValueError`).
fn answered<T>(result: std::result::Result<T, Lookup>, out: &mut Output) -> Result<Option<T>> {
    use crate::ErrorKind::{InvalidInput, Json, LimitExceeded};
    match result {
        Ok(answer) => Ok(Some(answer)),
        Err(Lookup::Failed(error))
            if ![InvalidInput, Json, LimitExceeded].contains(&error.kind()) =>
        {
            Err(error)
        }
        Err(reason) => {
            out.warn(format!("error: {reason}"));
            out.exit_code = NO_ANSWER;
            Ok(None)
        }
    }
}

/// Writes `graph` to `path`, or prints it.
fn give(graph: &Value, path: Option<&str>, view: &str, out: &mut Output) -> Result<()> {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        out.json(json_text(graph, None, true));
        return Ok(());
    };
    paths::write_json_atomic_compact(&expand(path), graph, true)?;
    out.line(format!(
        "wrote {} nodes, {} edges to {path} ({view})",
        count(graph, "nodes"),
        count(graph, "links")
    ));
    Ok(())
}

pub(crate) fn run(args: &[String], out: &mut Output) -> Result<()> {
    let help = |arg: &String| ["-h", "--help", "-?", "help"].contains(&arg.as_str());
    let Some((command, rest)) = args.split_first() else {
        out.warn(program_text(USAGE));
        out.exit_code = USAGE_ERROR;
        return Ok(());
    };
    if help(command) || matches!(rest, [only] if only != "help" && help(only)) {
        out.line(program_text(USAGE));
        return Ok(());
    }
    match command_line(command, rest.to_vec(), out)? {
        Ok(()) => {}
        Err(message) => {
            out.warn(program_text(&message));
            out.exit_code = USAGE_ERROR;
        }
    }
    Ok(())
}

/// Runs one subcommand. The inner error is a command line that cannot be
/// read, with what is printed for it.
fn command_line(
    command: &str,
    mut rest: Vec<String>,
    out: &mut Output,
) -> Result<std::result::Result<(), String>> {
    macro_rules! option {
        ($name:literal) => {
            match take(&mut rest, $name) {
                Ok(value) => value,
                Err(message) => return Ok(Err(message)),
            }
        };
    }
    let named = option!("--history").filter(|path| !path.is_empty());
    let place = Place {
        named: named.is_some(),
        path: named.map_or_else(
            || Path::new(paths::OUT_DIR.as_str()).join("history.json"),
            |path| expand(&path),
        ),
    };
    if command == "stats" {
        stats(&place, out)?;
        return Ok(Ok(()));
    }
    let Some(usage) = usage_of(command) else {
        return Ok(Err(format!(
            "error: unknown history subcommand '{command}'\n{USAGE}"
        )));
    };
    let usage = format!("Usage: graphicle-graph history {usage}");
    if rest.is_empty() {
        return Ok(Err(usage));
    }
    // What is left once the options are taken out.
    macro_rules! argument {
        () => {
            match rest.first() {
                Some(argument) => argument.as_str(),
                None => return Ok(Err(usage)),
            }
        };
    }
    match command {
        "timeline" => timeline(&place, argument!(), out)?,
        "export-sqlite" => {
            let path = argument!();
            let written = crate::bitemporal::export_sqlite(&place.load()?, &expand(path))?;
            out.line(format!(
                "wrote {} versions, {} commits to {path}",
                written.versions, written.commits
            ));
        }
        "as-of" => {
            let path = option!("--out");
            let tx_at = option!("--tx");
            let store = option!("--store").filter(|store| !store.is_empty());
            let valid_at = rest.first().map(String::as_str);
            let tx_at = tx_at.as_deref();
            let graph = match store {
                Some(store) => Store::open(&expand(&store))?.as_of(valid_at, tx_at)?,
                None => place.load()?.as_of(valid_at, tx_at),
            };
            let tx = tx_at.filter(|tx| !tx.is_empty()).unwrap_or("now");
            let view = format!("valid_at={}, tx_at={tx}", shown(valid_at));
            give(&graph, path.as_deref(), &view, out)?;
        }
        "at-commit" => {
            let path = option!("--out");
            let store = option!("--store").filter(|store| !store.is_empty());
            let sha = argument!();
            let graph = match store {
                Some(store) => Store::open(&expand(&store))
                    .map_err(Lookup::from)
                    .and_then(|store| store.at_commit(sha)),
                None => place
                    .load()
                    .map_err(Lookup::from)
                    .and_then(|history| history.at_commit(sha)),
            };
            if let Some(graph) = answered(graph, out)? {
                give(&graph, path.as_deref(), &format!("at commit {sha}"), out)?;
            }
        }
        "neighbors" | "cite" => {
            let sha = option!("--at-commit");
            let valid_at = option!("--as-of");
            let tx_at = option!("--tx");
            let view = View {
                sha: sha.as_deref(),
                valid_at: valid_at.as_deref(),
                tx_at: tx_at.as_deref(),
            };
            if command == "neighbors" {
                let store = option!("--store").filter(|store| !store.is_empty());
                neighbors(&place, store.as_deref(), argument!(), &view, out)?;
            } else {
                let repo = option!("--repo").filter(|repo| !repo.is_empty());
                let context = option!("--context").unwrap_or_else(|| "0".to_owned());
                let Ok(context) = context.trim().parse() else {
                    return Ok(Err("error: --context must be an integer".to_owned()));
                };
                let repo = repo.map_or_else(|| ".".into(), |repo| expand(&repo));
                cite(&place, argument!(), &repo, &view, context, out)?;
            }
        }
        _ => {
            let policy = option!("--policy");
            let policy = match policy.as_deref().map(Policy::parse) {
                None => Policy::default(),
                Some(Some(policy)) => policy,
                Some(None) => {
                    let all = Policy::ALL.map(Policy::as_str).join(", ");
                    return Ok(Err(format!("error: --policy must be one of {all}")));
                }
            };
            let valid_time = option!("--valid");
            let tx_time = option!("--tx");
            let commit = option!("--commit");
            let partial = rest.iter().position(|arg| arg == "--partial");
            if let Some(at) = partial {
                rest.remove(at);
            }
            let how = Ingest {
                valid_time: valid_time.as_deref(),
                tx_time: tx_time.as_deref(),
                policy,
                partial: partial.is_some(),
                commit: commit.as_deref(),
            };
            ingest(&place, argument!(), how, out)?;
        }
    }
    Ok(Ok(()))
}

fn stats(place: &Place, out: &mut Output) -> Result<()> {
    let s = place.load()?.stats();
    out.line(format!(
        "history: {}  (schema {})",
        place.path.display(),
        s.schema
    ));
    for (kind, entities, versions, live, gone) in [
        (
            "nodes",
            s.node_entities,
            s.node_versions,
            s.node_live,
            s.node_tombstoned,
        ),
        (
            "edges",
            s.edge_entities,
            s.edge_versions,
            s.edge_live,
            s.edge_tombstoned,
        ),
    ] {
        out.line(format!(
            "  {kind}: {entities} entities, {versions} versions, {live} live, {gone} tombstoned"
        ));
    }
    out.line(format!("  commits recorded: {}", s.commits));
    Ok(())
}

fn timeline(place: &Place, selector: &str, out: &mut Output) -> Result<()> {
    let rows = place.load()?.timeline(selector);
    if rows.is_empty() {
        out.line(format!("no history for '{selector}'"));
    }
    for row in rows {
        let or = |time: &Option<String>, open: &str| {
            let time = time.clone().filter(|time| !time.is_empty());
            time.unwrap_or_else(|| open.to_owned())
        };
        let tag = [&row.relation, &row.confidence]
            .into_iter()
            .flatten()
            .find(|tag| crate::build_normalize::truthy(tag))
            .map_or_else(|| row.kind.to_owned(), string);
        out.line(format!("[{}] {} ({tag})", row.kind, row.entity));
        out.line(format!(
            "    valid: {} -> {}",
            shown(row.valid_from.as_deref()),
            or(&row.valid_to, "open")
        ));
        out.line(format!(
            "    tx:    {} -> {}",
            shown(row.tx_from.as_deref()),
            or(&row.tx_to, "current")
        ));
    }
    Ok(())
}

fn neighbors(
    place: &Place,
    store: Option<&str>,
    id: &str,
    view: &View,
    out: &mut Output,
) -> Result<()> {
    let found = match store {
        Some(store) => Store::open(&expand(store))
            .map_err(Lookup::from)
            .and_then(|store| store.neighbors(id, view)),
        None => place
            .load()
            .map_err(Lookup::from)
            .and_then(|history| history.neighbors(id, view)),
    };
    let Some(found) = answered(found, out)? else {
        return Ok(());
    };
    if found.node.is_none() && found.edges.is_empty() {
        out.line(format!("no neighbourhood for '{id}' in this view"));
        return Ok(());
    }
    let label = found.node.as_ref().and_then(|node| node.get("label"));
    out.line(format!(
        "{}  ({} edges, {} neighbours)",
        label.map_or_else(|| id.to_owned(), string),
        found.edges.len(),
        found.neighbors.len()
    ));
    for edge in &found.edges {
        let field =
            |key: &str, missing: &str| edge.get(key).map_or_else(|| missing.to_owned(), string);
        out.line(format!(
            "  [{}] {} -> {}",
            field("relation", ""),
            field("source", "None"),
            field("target", "None")
        ));
    }
    Ok(())
}

fn cite(
    place: &Place,
    selector: &str,
    repo: &Path,
    view: &View,
    context: i64,
    out: &mut Output,
) -> Result<()> {
    let history = place.load()?;
    let Some(rows) = answered(history.cite(selector, repo, view, context), out)? else {
        return Ok(());
    };
    if rows.is_empty() {
        out.line(format!("no history for '{selector}'"));
    }
    for row in rows {
        let place = match (&row.file, row.line) {
            (Some(file), Some(line)) if line != 0 => format!("{file}:{line}"),
            _ => "(no location)".to_owned(),
        };
        let source = row.source.map(|source| format!(" @ {source}"));
        out.line(format!(
            "[{}] {}  {place}{}",
            row.kind,
            row.entity,
            source.unwrap_or_default()
        ));
        let lines = row.text.unwrap_or_default();
        for line in &lines {
            out.line(format!("  {:>5}  {}", line.n, line.line));
        }
        if lines.is_empty() {
            out.line(format!("  -- {}", row.reason.unwrap_or("unavailable")));
        }
    }
    Ok(())
}

fn ingest(place: &Place, graph: &str, how: Ingest, out: &mut Output) -> Result<()> {
    let path = expand(graph);
    if !path.exists() {
        return Err(format!("not found: {graph}").into());
    }
    let read = crate::cli_state::read_graph(&path)?;
    let mut history = place.load()?;
    let folder = path.parent().unwrap_or(Path::new(""));
    let given = |time: Option<&str>| time.filter(|time| !time.is_empty()).map(str::to_owned);
    let tx_time = given(how.tx_time).unwrap_or_else(now_iso);
    let valid_time = given(how.valid_time)
        .or_else(|| git_commit_time(folder))
        .unwrap_or_else(|| tx_time.clone());
    let commit = match how.commit {
        Some(commit) => Some(commit.to_owned()),
        None => git_head_sha(folder),
    };
    let how = Ingest {
        tx_time: Some(&tx_time),
        valid_time: Some(&valid_time),
        commit: commit.as_deref(),
        ..how
    };
    let report = history.ingest(&read, &how)?;
    place.save(&history)?;
    let recorded = commit.as_deref().filter(|commit| !commit.is_empty());
    out.line(format!(
        "ingested {graph} with policy={} (valid_time={valid_time}, commit={}):",
        how.policy.as_str(),
        crate::bitemporal::short(recorded.unwrap_or("-"))
    ));
    out.line(format!(
        "  +{} new, {} reappeared, {} revised, {} corrected, {} kept, {} tombstoned, \
         {} unchanged",
        report.added,
        report.reappeared,
        report.revised,
        report.superseded,
        report.kept_existing,
        report.tombstoned,
        report.unchanged
    ));
    Ok(())
}

/// `_ingest_history_sidecar`: folds the graph an update of `folder` just
/// built into the history beside it. A failure is told and leaves the update
/// a success.
pub(crate) fn fold_update(folder: &Path, out: &mut Output) {
    let output = folder.join(paths::OUT_DIR.as_str());
    let (graph, history) = (output.join("graph.json"), output.join("history.json"));
    if !graph.exists() {
        return;
    }
    let tx_time = now_iso();
    let valid_time = git_commit_time(folder).unwrap_or_else(|| tx_time.clone());
    let commit = git_head_sha(folder);
    let fold = || {
        let mut log = History::load(&history)?;
        let report = log.ingest(
            &crate::cli_state::read_graph(&graph)?,
            &Ingest {
                valid_time: Some(&valid_time),
                tx_time: Some(&tx_time),
                commit: commit.as_deref(),
                ..Default::default()
            },
        )?;
        log.save_in_output(&history)?;
        crate::Result::Ok(report)
    };
    match fold() {
        Err(error) => out.warn(format!("[graphicle history] skipped: {error}")),
        Ok(report) => out.line(format!(
            "History updated ({}): +{} new, {} reappeared, {} revised, {} corrected, \
             {} tombstoned, {} unchanged (valid_time={valid_time})",
            history.display(),
            report.added,
            report.reappeared,
            report.revised,
            report.superseded,
            report.tombstoned,
            report.unchanged
        )),
    }
}
