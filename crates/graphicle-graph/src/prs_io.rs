// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/prs.py
use crate::{
    Result, fsutil,
    git_run::{CheckedGit, GitUse, NOT_RUN},
    llm_config::{Environment, claude_command},
    process,
    prs::{ImpactIndex, PRInfo, Timestamp, build_community_labels, parse_ci},
    security,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Completed {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}
pub trait Commands: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
        input: Option<&str>,
    ) -> Result<Completed>;
    /// Claude Code with `args`.
    fn run_claude(&self, args: &[String], timeout: Duration, input: &str) -> Result<Completed> {
        self.run("claude", args, timeout, Some(input))
    }
}
#[derive(Default)]
pub struct NativeCommands {
    pub cwd: Option<PathBuf>,
}
impl Commands for NativeCommands {
    fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
        input: Option<&str>,
    ) -> Result<Completed> {
        // `gh` starts git in its folder too (`git remote -v`, `git config`,
        // `git rev-parse`), so the folder is checked for both.
        let mut command = Command::new(program);
        let mut folder = self.cwd.clone();
        if matches!(program, "git" | "gh") {
            let here = self.cwd.as_deref().unwrap_or(Path::new("."));
            let uses = match args.first().map(String::as_str) {
                Some("worktree") => GitUse::WorkTrees,
                _ => GitUse::Query,
            };
            match CheckedGit::open(here, uses) {
                Ok(git) if program == "git" => {
                    command = git.command(command);
                    folder = None;
                }
                Ok(_) => (),
                // Told the repository by name, `gh` needs none in its
                // folder: it runs in an empty one.
                Err(_) if program == "gh" && names_a_repository(args) => {
                    folder = crate::detect_ignore::git_probe_folder();
                    if folder.is_none() {
                        return Err("no temporary folder could be made for gh".into());
                    }
                }
                Err(reason) => return Err(reason.into()),
            }
        }
        command.args(args);
        for key in [
            "GRAPHICLE_DATABASE_URL",
            "PGPASSFILE",
            "PGPASSWORD",
            "DATABASE_URL",
        ] {
            command.env_remove(key);
        }
        if let Some(folder) = &folder {
            command.current_dir(folder);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let out = process::capture_with_input(
            &mut command,
            timeout,
            input.map(|s| s.as_bytes().to_vec()),
        )
        .map_err(crate::Error::from)?;
        Ok(Completed {
            code: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
    /// Not in the working folder, which is the repository whose pull requests
    /// are ranked: see [`crate::agent_cli`].
    fn run_claude(&self, args: &[String], timeout: Duration, input: &str) -> Result<Completed> {
        let env: Environment = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let executable = claude_command(&env).ok_or("Claude Code CLI not found on $PATH")?;
        let out = crate::agent_cli::Claude::default()
            .run(
                &executable,
                &env,
                args,
                None,
                timeout,
                Some(input.as_bytes().to_vec()),
            )
            .map_err(crate::Error::from)?;
        Ok(Completed {
            code: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
}
/// Whether the arguments of a `gh` command name the repository it is for.
fn names_a_repository(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--repo")
        || matches!(args, [repo, view, name, ..]
            if repo == "repo" && view == "view" && !name.starts_with('-'))
}
/// Whether `repo` is a repository as `gh --repo` takes it: `OWNER/NAME`,
/// `HOST/OWNER/NAME` or the repository's address. Nothing that `gh` would
/// read as an option.
pub fn valid_github_repo(repo: &str) -> bool {
    if repo.len() > 200 {
        return false;
    }
    let part = |part: &str| {
        !matches!(part, "" | "." | "..")
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    let path = |path: &str| {
        path.split_once('/')
            .is_some_and(|(owner, name)| part(owner) && part(name))
    };
    let host = |host: &str| {
        let (name, port) = match host.split_once(':') {
            Some((name, port)) => (name, Some(port)),
            None => (host, None),
        };
        part(name)
            && !name.starts_with('.')
            && port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    if let Some(rest) = repo
        .strip_prefix("https://")
        .or_else(|| repo.strip_prefix("http://"))
        .or_else(|| repo.strip_prefix("ssh://git@"))
    {
        return rest
            .trim_end_matches('/')
            .split_once('/')
            .is_some_and(|(name, rest)| host(name) && path(rest));
    }
    if let Some(rest) = repo.strip_prefix("git@") {
        return rest
            .split_once(':')
            .is_some_and(|(name, rest)| part(name) && path(rest));
    }
    // Three plain words are no host and repository, unless the first is the
    // host the user chose.
    let named = |name: &str| {
        name.contains(['.', ':'])
            || std::env::var("GH_HOST").is_ok_and(|chosen| name.eq_ignore_ascii_case(&chosen))
    };
    path(repo)
        || repo
            .split_once('/')
            .is_some_and(|(name, rest)| host(name) && named(name) && path(rest))
}
pub fn gh(commands: &dyn Commands, args: &[String]) -> Option<Value> {
    commands
        .run("gh", args, Duration::from_secs(30), None)
        .ok()
        .and_then(answer)
}
/// The JSON that a `gh` command printed; `None` when it failed.
fn answer(out: Completed) -> Option<Value> {
    if out.code != Some(0) {
        return None;
    }
    serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).ok()
}
pub fn detect_default_branch(commands: &dyn Commands, repo: Option<&str>) -> String {
    let mut args = vec!["repo".into(), "view".into()];
    if let Some(repo) = repo.filter(|s| !s.is_empty()) {
        if !valid_github_repo(repo) {
            return "main".into();
        }
        args.push(repo.into());
    }
    args.extend(["--json".into(), "defaultBranchRef".into()]);
    if let Some(data) = gh(commands, &args)
        && let Some(branch) = data["defaultBranchRef"]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
    {
        return branch.into();
    }
    if repo.is_none_or(|s| s.is_empty()) {
        let args = ["symbolic-ref".into(), "refs/remotes/origin/HEAD".into()];
        if let Ok(result) = commands.run("git", &args, Duration::from_secs(5), None)
            && result.code == Some(0)
        {
            let refname = String::from_utf8_lossy(&result.stdout);
            let refname = refname.trim_matches(crate::dedup_strings::whitespace);
            // Strip the prefix rather than keep the last segment, so a
            // default branch with a slash in its name (release/2.x) survives
            // whole (Graphify 0.9.93, #4534).
            if !refname.is_empty() {
                let branch = refname
                    .strip_prefix("refs/remotes/origin/")
                    .unwrap_or(refname);
                return if branch.is_empty() { "main" } else { branch }.into();
            }
        }
    }
    "main".into()
}
/// The fields every PR query asks `gh` for (Graphify 0.9.87).
pub const PR_JSON_FIELDS: &str = "number,title,state,headRefName,baseRefName,author,isDraft,reviewDecision,statusCheckRollup,updatedAt";
/// One PR record of `gh pr list` or `gh pr view` (Graphify 0.9.87,
/// `_parse_pr_dict`): missing optional fields take their defaults, and a
/// missing update time is now.
pub fn parse_pr_dict(item: &Value, expected_base: &str) -> Result<PRInfo> {
    let text = |k: &str| item[k].as_str().unwrap_or("").to_owned();
    let updated = item["updatedAt"].as_str().filter(|s| !s.is_empty());
    Ok(PRInfo {
        number: item["number"].as_i64().unwrap_or(0),
        title: text("title"),
        branch: text("headRefName"),
        base_branch: text("baseRefName"),
        author: if crate::build::truthy(&item["author"]) {
            item["author"]["login"].as_str().unwrap_or("?").into()
        } else {
            "?".into()
        },
        is_draft: item["isDraft"].as_bool().unwrap_or(false),
        review_decision: item["reviewDecision"].as_str().unwrap_or("").into(),
        ci_status: parse_ci(
            item["statusCheckRollup"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        )
        .into(),
        updated_at: match updated {
            Some(raw) => Timestamp::parse(&raw.replace('Z', "+00:00"))?,
            None => Timestamp::now(),
        },
        expected_base: expected_base.into(),
        worktree_path: None,
        communities_touched: vec![],
        nodes_affected: 0,
        files_changed: vec![],
    })
}
pub fn fetch_prs(
    commands: &dyn Commands,
    repo: Option<&str>,
    base: Option<&str>,
    limit: i64,
) -> Result<Vec<PRInfo>> {
    let base = base
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| detect_default_branch(commands, repo));
    let mut args = vec![
        "pr".into(),
        "list".into(),
        "--state".into(),
        "open".into(),
        "--limit".into(),
        limit.to_string(),
        "--json".into(),
        PR_JSON_FIELDS.into(),
    ];
    if let Some(repo) = repo.filter(|s| !s.is_empty()) {
        if !valid_github_repo(repo) {
            return Err("Invalid GitHub repository slug; expected owner/repo".into());
        }
        args.extend(["--repo".into(), repo.into()]);
    }
    let data = match commands.run("gh", &args, Duration::from_secs(30), None) {
        // The folder's own git configuration is the reason, and says so.
        Err(refused) if refused.to_string().starts_with(NOT_RUN) => return Err(refused),
        done => done
            .ok()
            .and_then(answer)
            .ok_or("gh CLI not found or not authenticated. Run: gh auth login")?,
    };
    let raw = data.as_array().ok_or("GitHub PR list must be an array")?;
    raw.iter().map(|item| parse_pr_dict(item, &base)).collect()
}
/// One open PR by number, for `prs <N>` when it is not among the open PRs
/// listed (Graphify 0.9.87, #3829): `None` when `gh` has no such PR or it is
/// closed or merged.
pub fn fetch_pr(
    commands: &dyn Commands,
    number: i64,
    repo: Option<&str>,
    base: Option<&str>,
) -> Result<Option<PRInfo>> {
    if number < 1 {
        return Err("PR number must be a positive integer".into());
    }
    let base = base
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| detect_default_branch(commands, repo));
    let mut args = vec![
        "pr".into(),
        "view".into(),
        number.to_string(),
        "--json".into(),
        PR_JSON_FIELDS.into(),
    ];
    if let Some(repo) = repo.filter(|s| !s.is_empty()) {
        if !valid_github_repo(repo) {
            return Err("Invalid GitHub repository slug; expected owner/repo".into());
        }
        args.extend(["--repo".into(), repo.into()]);
    }
    let Some(raw) = gh(commands, &args).filter(Value::is_object) else {
        return Ok(None);
    };
    if raw["state"] != "OPEN" {
        return Ok(None);
    }
    parse_pr_dict(&raw, &base).map(Some)
}
pub fn fetch_pr_files(commands: &dyn Commands, number: i64, repo: Option<&str>) -> Vec<String> {
    if number < 1 {
        return vec![];
    }
    let mut args = vec![
        "pr".into(),
        "diff".into(),
        number.to_string(),
        "--name-only".into(),
    ];
    if let Some(repo) = repo.filter(|s| !s.is_empty()) {
        if !valid_github_repo(repo) {
            return vec![];
        }
        args.extend(["--repo".into(), repo.into()]);
    }
    let Ok(out) = commands.run("gh", &args, Duration::from_secs(30), None) else {
        return vec![];
    };
    if out.code != Some(0) {
        return vec![];
    }
    fsutil::split_lines(&String::from_utf8_lossy(&out.stdout))
        .map(|s| s.trim_matches(crate::dedup_strings::whitespace))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub fn parse_worktrees(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut current = None;
    for line in fsutil::split_lines(text) {
        if line.is_empty() {
            current = None;
        } else if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(path.to_owned());
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = current.as_ref().filter(|s| !s.is_empty())
        {
            out.insert(branch.into(), path.clone());
        }
    }
    out
}
pub fn fetch_worktrees(commands: &dyn Commands) -> BTreeMap<String, String> {
    match commands.run(
        "git",
        &["worktree".into(), "list".into(), "--porcelain".into()],
        Duration::from_secs(10),
        None,
    ) {
        Ok(out) if out.code == Some(0) => parse_worktrees(&String::from_utf8_lossy(&out.stdout)),
        _ => BTreeMap::new(),
    }
}
pub fn load_graph_json(path: &Path, cap: Option<u64>) -> Option<Value> {
    if crate::stored_paths::check_graph_file(path).is_err() {
        return None;
    }
    let limit = cap.unwrap_or_else(security::max_graph_file_bytes);
    security::check_graph_file_size_cap_with(path, limit).ok()?;
    let bytes = fsutil::read_local_bounded(path, limit).ok()?;
    serde_json::from_slice(&bytes).ok()
}
/// Graph impact of each PR's changed files, fetched concurrently; PRs with
/// the wrong base are skipped unless `include_wrong_base` (a `prs <N>` detail
/// view, Graphify 0.9.87).
pub fn attach_graph_impact(
    commands: &dyn Commands,
    prs: &mut [PRInfo],
    path: &Path,
    repo: Option<&str>,
    now: i64,
    cap: Option<u64>,
    include_wrong_base: bool,
) -> Result<Value> {
    let Some(data) = load_graph_json(path, cap).filter(crate::build::truthy) else {
        return Ok(serde_json::json!({}));
    };
    let index = ImpactIndex::from_nodes(data["nodes"].as_array().into_iter().flatten())?;
    let jobs: Vec<_> = prs
        .iter()
        .enumerate()
        .filter(|(_, p)| include_wrong_base || p.status(now) != "WRONG-BASE")
        .map(|(i, p)| (i, p.number))
        .collect();
    let next = AtomicUsize::new(0);
    let batches = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..jobs.len().min(8) {
            handles.push(scope.spawn(|| {
                let mut results = Vec::new();
                loop {
                    let j = next.fetch_add(1, Ordering::Relaxed);
                    let Some((i, number)) = jobs.get(j) else {
                        break;
                    };
                    results.push((*i, fetch_pr_files(commands, *number, repo)));
                }
                results
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect::<Vec<_>>()
    });
    for batch in batches {
        for (i, files) in batch {
            let (communities, nodes) = index.impact(&files);
            prs[i].files_changed = files;
            prs[i].communities_touched = communities;
            prs[i].nodes_affected = nodes;
        }
    }
    build_community_labels(&data, 4)
}

#[cfg(test)]
mod m2c_tests {
    use super::valid_github_repo;

    #[test]
    fn github_repo_slug_validation_blocks_flags_and_traversal() {
        assert!(valid_github_repo("owner/repo-name.rs"));
        assert!(!valid_github_repo("--host=evil.com"));
        assert!(!valid_github_repo("../secret/repo"));
        assert!(!valid_github_repo("owner"));
        assert!(!valid_github_repo("owner/repo/extra"));
    }
}

#[cfg(test)]
mod repository_tests {
    use super::*;

    /// `gh` that knows the default branch of any repository it is asked for.
    struct Gh;
    impl Commands for Gh {
        fn run(
            &self,
            program: &str,
            args: &[String],
            _: Duration,
            _: Option<&str>,
        ) -> Result<Completed> {
            assert_eq!(program, "gh");
            assert_eq!(args[..2], ["repo", "view"]);
            Ok(Completed {
                code: Some(0),
                stdout: br#"{"defaultBranchRef":{"name":"trunk"}}"#.to_vec(),
                stderr: vec![],
            })
        }
    }

    #[test]
    fn a_repository_may_name_its_host() {
        for repo in [
            "owner/name",
            "github.example.com/owner/name",
            "github.example.com:8443/owner/name",
            "https://github.example.com/owner/name",
            "https://github.com/owner/name.git",
            "ssh://git@github.example.com/owner/name.git",
            "git@github.example.com:owner/name.git",
        ] {
            assert!(valid_github_repo(repo), "{repo}");
            assert_eq!(detect_default_branch(&Gh, Some(repo)), "trunk", "{repo}");
        }
        for repo in [
            "",
            "https://github.com",
            "https://github.com/owner",
            "https://-x/owner/name",
            "https://github.com/../name",
            "github.com/owner/name/extra",
            "github.com:x/owner/name",
            "-h.com/owner/name",
            "git@github.com:--web/name",
        ] {
            assert!(!valid_github_repo(repo), "{repo}");
        }
    }
}
