// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/__main__.py, graphify/serve.py
//! Read-only pull-request tools for the native MCP service.
use crate::{Result, graph::Graph, prs, serve_search::text};
use serde_json::Value;
/// Whether `repo`, which a connected client wrote, names a repository on
/// github.com or on the host the user chose for `gh` (`GH_HOST`): `OWNER/NAME`,
/// `HOST/OWNER/NAME` or a repository's address. `gh` would ask any other host,
/// and send it the token of `GH_ENTERPRISE_TOKEN` when that is set. Nothing
/// that starts with `-`, which `gh repo view` would read as an option. A
/// deliberate difference: upstream passes the text on.
fn names_a_known_host(repo: &str, chosen: Option<&str>) -> bool {
    let known = |host: &str| {
        host.eq_ignore_ascii_case("github.com")
            || chosen.is_some_and(|chosen| !host.is_empty() && host.eq_ignore_ascii_case(chosen))
    };
    let plain = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    let path = |path: &str| {
        path.split_once('/')
            .is_some_and(|(owner, name)| plain(owner) && plain(name))
    };
    if let Some(rest) = repo
        .strip_prefix("https://")
        .or_else(|| repo.strip_prefix("http://"))
        .or_else(|| repo.strip_prefix("ssh://git@"))
    {
        return rest
            .trim_end_matches('/')
            .split_once('/')
            .is_some_and(|(host, rest)| known(host) && path(rest));
    }
    if let Some(rest) = repo.strip_prefix("git@") {
        return rest
            .split_once(':')
            .is_some_and(|(host, rest)| known(host) && path(rest));
    }
    path(repo)
        || repo
            .split_once('/')
            .is_some_and(|(host, rest)| known(host) && path(rest))
}
pub fn call(g: &Graph, name: &str, args: &Value, commands: &dyn prs::Commands) -> Result<String> {
    let repo = args["repo"].as_str().filter(|s| !s.is_empty());
    if let Some(repo) = repo
        && (!crate::prs_io::valid_github_repo(repo)
            || !names_a_known_host(repo, std::env::var("GH_HOST").ok().as_deref()))
    {
        return Err(crate::Error::invalid(
            "Invalid GitHub repository slug; expected owner/repo",
        ));
    }
    let now = chrono::Utc::now().timestamp_micros();
    if name == "get_pr_impact" {
        // Anything but a positive integer is refused before gh runs
        // (Graphify 0.9.131, #6038).
        let refused = || Ok("error: pr_number must be a positive integer".to_string());
        let number = match &args["pr_number"] {
            Value::Number(n) => match n.as_i64().or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite())
                    .map(|f| f.trunc() as i64)
            }) {
                Some(n) => n,
                None => return refused(),
            },
            Value::String(s) => match crate::llm_config::parse_integer(s) {
                Some(n) => n,
                None => return refused(),
            },
            _ => return refused(),
        };
        if number < 1 {
            return refused();
        }
        let mut view = vec![
            "pr".into(),
            "view".into(),
            "--json".into(),
            "title,headRefName,baseRefName,author,isDraft,reviewDecision,statusCheckRollup,updatedAt"
                .into(),
        ];
        if let Some(repo) = repo {
            view.extend(["--repo".into(), repo.into()]);
        }
        view.extend(["--".into(), number.to_string()]);
        let pr = prs::gh(commands, &view)
            .ok_or_else(|| format!("PR #{number} not found or gh not authenticated."))?;
        let files = prs::fetch_pr_files(commands, number, repo);
        if files.is_empty() {
            return Ok(format!(
                "PR #{number}: no changed files found (may require gh auth)."
            ));
        }
        let (comms, nodes) = prs::compute_pr_impact(&files, g)?;
        let empty = vec![];
        let ci = prs::parse_ci(pr["statusCheckRollup"].as_array().unwrap_or(&empty));
        let review = pr["reviewDecision"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let author = pr["author"]["login"].as_str().unwrap_or("?");
        let mut lines = vec![
            format!("PR #{number}: {}", text(&pr["title"])),
            format!("CI: {ci}  Review: {review}"),
            format!("Base: {}  Author: {author}", text(&pr["baseRefName"])),
            format!(
                "\nGraph impact: {nodes} nodes across {} communities",
                comms.len()
            ),
            format!(
                "Communities touched: {}",
                crate::python_compat::repr(&serde_json::json!(comms))
            ),
            format!("Files changed ({}):", files.len()),
        ];
        lines.extend(files.iter().take(20).map(|f| format!("  {f}")));
        if files.len() > 20 {
            lines.push(format!("  … and {} more", files.len() - 20));
        }
        return Ok(lines.join("\n"));
    }
    let base = args["base"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| prs::detect_default_branch(commands, repo));
    let mut prs = prs::fetch_prs(commands, repo, Some(&base), 100)?;
    let worktrees = prs::fetch_worktrees(commands);
    for pr in &mut prs {
        pr.worktree_path = worktrees.get(&pr.branch).cloned();
    }
    if name == "list_prs" {
        return Ok(prs::format_prs_text(&prs, &base, now));
    }
    prs.retain(|p| p.base_branch == base && !matches!(p.status(now), "WRONG-BASE" | "STALE"));
    if prs.is_empty() {
        return Ok(format!("No actionable PRs targeting {base}."));
    }
    for chunk in prs.chunks_mut(8) {
        std::thread::scope(|scope| {
            let tasks = chunk
                .iter()
                .map(|p| {
                    let n = p.number;
                    scope.spawn(move || prs::fetch_pr_files(commands, n, repo))
                })
                .collect::<Vec<_>>();
            for (pr, t) in chunk.iter_mut().zip(tasks) {
                let files = t.join().unwrap_or_default();
                if !files.is_empty() {
                    if let Ok((comms, nodes)) = prs::compute_pr_impact(&files, g) {
                        pr.communities_touched = comms;
                        pr.nodes_affected = nodes;
                    }
                    pr.files_changed = files;
                }
            }
        });
    }
    let header = format!(
        "Actionable PRs targeting {base}: {}\nRank these by review priority. Higher blast_radius = more graph communities affected = higher merge risk.\n",
        prs.len()
    );
    let mut lines = vec![header];
    prs.sort_by_key(|p| {
        prs::STATUS_ORDER
            .iter()
            .position(|s| *s == p.status(now))
            .unwrap_or(99)
    });
    for p in prs {
        let blast = p.blast_radius();
        let impact = if blast.is_empty() {
            String::new()
        } else {
            format!("  blast_radius={blast}")
        };
        let wt = p
            .worktree_path
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| format!("  worktree={s}"))
            .unwrap_or_default();
        lines.push(format!(
            "PR #{} [{}] CI={} review={} age={}d author={}{impact}{wt}\n  title: {}",
            p.number,
            p.status(now),
            p.ci_status,
            if p.review_decision.is_empty() {
                "none"
            } else {
                &p.review_decision
            },
            p.days_old(now),
            p.author,
            p.title
        ));
    }
    Ok(lines.join("\n\n"))
}

#[cfg(test)]
mod tests {
    use super::names_a_known_host;

    #[test]
    fn a_client_names_repositories_of_known_hosts_only() {
        for repo in [
            "octocat/hello-world",
            "o_o/r.js",
            "github.com/o/r",
            "GitHub.com/o/r",
            "https://github.com/o/r",
            "https://github.com/o/r/",
            "git@github.com:o/r.git",
            "ssh://git@github.com/o/r",
        ] {
            assert!(names_a_known_host(repo, None), "{repo}");
        }
        for repo in [
            "other.example/o/r",
            "https://other.example/o/r",
            "https://github.com@other.example/o/r",
            "https://other.example?github.com/o/r",
            "git@other.example:o/r",
            "ssh://other.example/o/r",
            "--web",
            "-w/r",
            "o/r/pulls/1",
            "r",
            "/o/r",
            "o/",
        ] {
            assert!(!names_a_known_host(repo, None), "{repo}");
            assert!(!names_a_known_host(repo, Some("")), "{repo}");
        }
        assert!(names_a_known_host("ghe.example/o/r", Some("ghe.example")));
        assert!(!names_a_known_host(
            "other.example/o/r",
            Some("ghe.example")
        ));
    }
}
