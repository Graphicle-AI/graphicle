//! The commits made in captured sessions, and so the session behind a commit.
//!
//! `git commit` prints `[branch 1a2b3c4] subject`, and a captured turn keeps
//! what its commands printed. The links are read from the stored turns each
//! time (`session.commits`) and stored nowhere: they pass the same access
//! check as the turn, and are gone when the session is forgotten.
//!
//! A link says that git printed the commit in that turn, not that the commit
//! is still in the repository: it may have been amended or rebased since. A
//! line counts only in the output of a tool whose call ran `git ... commit`,
//! so that a log, a file or a message that shows such a line makes no link by
//! itself (a pasted copy of a whole turn still would). A commit whose output
//! was not kept (`git commit --quiet`, or output over the capture limit) has
//! none.
use crate::store::{Store, repo, s};
use crate::{Error, Result, integer, memory, string};
use serde_json::{Value, json};
use std::sync::OnceLock;

/// Commits one reply lists.
const MAX_COMMITS: usize = 200;

/// One commit git reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    /// The abbreviated id, as printed.
    pub id: String,
    pub branch: String,
    pub subject: String,
}

/// What a line of a turn belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Message,
    Call,
    Output,
}

/// The commits git reported in the stored text of a turn, each once, in order.
pub fn commits(turn: &str) -> Vec<Commit> {
    static REPORT: OnceLock<regex::Regex> = OnceLock::new();
    static RUNS: OnceLock<regex::Regex> = OnceLock::new();
    static TOOL: OnceLock<regex::Regex> = OnceLock::new();
    let report = REPORT.get_or_init(|| {
        regex::Regex::new(
            r"^\[(?P<branch>detached HEAD|[^\s\[\]:~^?*\\]{1,200})(?: \(root-commit\))? (?P<id>[0-9a-f]{7,64})\](?: (?P<subject>.*))?$",
        )
        .expect("git's commit report")
    });
    // `commit` as git's own command, after options of git itself.
    let runs = RUNS.get_or_init(|| {
        regex::Regex::new(
            r#"\bgit(?:\s+(?:-[Cc]\s+\S+|--[a-z-]+(?:=\S+)?|-[a-zA-Z]+))*\s+commit(?:[\s"'\\;&|)]|$)"#,
        )
        .expect("git commit")
    });
    let tool = TOOL.get_or_init(|| {
        regex::Regex::new(
            r"^tool (?P<name>\S+?)(?P<output> output(?: \(error\))?)?:(?: (?P<rest>.*))?$",
        )
        .expect("a tool line of a turn")
    });
    let mut found: Vec<Commit> = Vec::new();
    // The tools of the current calls that ran a commit: several calls can
    // stand before their outputs.
    let mut committing: Vec<&str> = Vec::new();
    let (mut part, mut name) = (Part::Message, "");
    for line in turn.lines() {
        let mut shown = line;
        if let Some(head) = tool.captures(line) {
            let next = if head.name("output").is_some() {
                Part::Output
            } else {
                Part::Call
            };
            if next == Part::Call && part != Part::Call {
                committing.clear();
            }
            part = next;
            name = head.name("name").map_or("", |name| name.as_str());
            shown = head.name("rest").map_or("", |rest| rest.as_str());
        } else if ["user:", "assistant:"]
            .iter()
            .any(|who| line == *who || line.strip_prefix(who).is_some_and(|l| l.starts_with(' ')))
        {
            part = Part::Message;
        }
        match part {
            Part::Message => {}
            // A call is stored as JSON, its line breaks as two characters.
            Part::Call if runs.is_match(&shown.replace("\\n", "\n")) => committing.push(name),
            Part::Call => {}
            Part::Output => {
                if committing.contains(&name)
                    && let Some(printed) = report.captures(shown.trim_end())
                    && !found.iter().any(|commit| commit.id == printed["id"])
                {
                    found.push(Commit {
                        id: printed["id"].to_string(),
                        branch: printed["branch"].to_string(),
                        subject: printed
                            .name("subject")
                            .map_or("", |subject| subject.as_str())
                            .chars()
                            .take(200)
                            .collect(),
                    });
                }
            }
        }
    }
    found
}

/// Whether two commit ids, either abbreviated, can name the same commit.
fn same(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl Store {
    /// `session.commits` (read): the commits git reported in the captured
    /// turns the caller may read, the newest turn first. `commit` (an id or
    /// its first 7 or more digits) gives the turns that made it;
    /// `session_id` gives one session's.
    pub fn session_commits(&self, workspace: &str, token: &str, args: &Value) -> Result<Value> {
        let wanted = match args.get("commit").filter(|v| !v.is_null()) {
            None => None,
            Some(_) => {
                let id = string(args, "commit", 64)?.to_ascii_lowercase();
                if id.len() < 7 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::bad(
                        "commit must be a commit id, at least its first 7 digits",
                    ));
                }
                Some(id)
            }
        };
        let one_session = args
            .get("session_id")
            .filter(|v| !v.is_null())
            .map(|_| string(args, "session_id", 200))
            .transpose()?;
        let limit = integer(args, "limit", 50, MAX_COMMITS)?.max(1);
        self.authorized_read(workspace, token, "read", |db, p| {
            let repository = repo(db, p, string(args, "repository_id", 100)?)?;
            let mut found = Vec::new();
            for doc in memory::connector_documents(db, &repository, p)? {
                let turn = &doc["metadata"];
                let Some(session) = turn["session_id"].as_str() else {
                    continue;
                };
                if turn["capture_policy"].is_null()
                    || one_session.is_some_and(|id| id != session)
                {
                    continue;
                }
                for commit in commits(s(&doc, "content")).into_iter().rev() {
                    if wanted.as_ref().is_none_or(|id| same(id, &commit.id)) {
                        found.push(json!({"commit":commit.id,"branch":commit.branch,
                            "subject":commit.subject,"session_id":session,"client":turn["client"],
                            "turn":turn["turn"],"source_id":doc["id"],"title":doc["title"],
                            "time":doc["recorded_at"]}));
                    }
                }
            }
            found.sort_by(|a, b| {
                (s(b, "time"), b["turn"].as_u64(), s(b, "source_id")).cmp(&(
                    s(a, "time"),
                    a["turn"].as_u64(),
                    s(a, "source_id"),
                ))
            });
            let total = found.len();
            found.truncate(limit);
            Ok(json!({"commits":found,"total":total,
                "basis":"printed by git commit in the captured turn; not checked against the repository",
                "details":"read_project_source with a source_id returns the full turn"}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(turn: &str) -> Vec<String> {
        commits(turn).into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn a_commit_counts_where_git_printed_it() {
        let turn = "user: commit it\n\
            tool Bash: {\"command\":\"cargo fmt && git -C . commit -m 'Fix the retry'\"}\n\
            tool Bash output: [main 1a2b3c4] Fix the retry\n 1 file changed, 2 insertions(+)\n\
            tool Bash: {\"command\":\"git commit -m Start\"}\n\
            tool Bash output: warning: LF will be replaced\n[feature/x (root-commit) 0123456789] Start [again]\n\
            assistant: Done, see [main 9999999] elsewhere.\n[main 8888888] not git";
        assert_eq!(
            commits(turn),
            [
                Commit {
                    id: "1a2b3c4".into(),
                    branch: "main".into(),
                    subject: "Fix the retry".into()
                },
                Commit {
                    id: "0123456789".into(),
                    branch: "feature/x".into(),
                    subject: "Start [again]".into()
                }
            ]
        );
    }

    #[test]
    fn a_commit_in_a_longer_script_counts() {
        for call in [
            r#"{"command":"cd app\ngit commit -m 'x'"}"#,
            "cargo test\ngit -c user.name=a --no-pager commit -m x",
            r#"{"command":"git add -A && git commit"}"#,
        ] {
            let turn = format!("tool mcp:shell: {call}\ntool mcp:shell output: \n[main 1a2b3c4] ");
            assert_eq!(ids(&turn), ["1a2b3c4"], "{call}");
        }
    }

    #[test]
    fn a_line_that_only_looks_like_a_commit_makes_no_link() {
        // A file that shows such a line, with no commit run in the turn.
        assert!(
            ids("user: look\ntool Read: notes.md\ntool Read output: [main 1a2b3c4] Old\n")
                .is_empty()
        );
        // A person's or an assistant's words.
        assert!(
            ids("user: git commit\n[main 1a2b3c4] Pasted\nassistant: ok\n[main 1a2b3c5] x")
                .is_empty()
        );
        // Printed before anything was committed, and not an id at all.
        assert!(
            ids("tool Bash: git log\ntool Bash output: [main 1a2b3c4] Old\ntool Bash: git commit -q -m x\ntool Bash output: [main tagged12] no")
                .is_empty()
        );
        // `commit` is not what git was asked to do, or another tool's output.
        for call in [
            "git show -s HEAD\",\"description\":\"the last commit\"}",
            "git commit-tree HEAD",
            "git log --grep=commit",
        ] {
            let turn = format!("tool Bash: {call}\ntool Bash output: [main 1a2b3c4] Old");
            assert!(ids(&turn).is_empty(), "{call}");
        }
        let later = "tool Bash: git commit -m x\ntool Read: a.md\ntool Read output: [main 1a2b3c5] a\n\
            tool Bash output: [main 1a2b3c4] x\ntool Read: b.md\ntool Bash output: [main 1a2b3c6] b";
        assert_eq!(ids(later), ["1a2b3c4"]);
        // A hook's log line in the commit's own output.
        let hook = "tool Bash: git commit -m x\ntool Bash output: [2026-05-01 10:00:00 deadbeef] ok\n[detached HEAD 1a2b3c4] x";
        assert_eq!(ids(hook), ["1a2b3c4"]);
        assert!(same("1a2b3c4", "1a2b3c4d5e6f") && !same("1a2b3c4", "1a2b3c5"));
    }
}
