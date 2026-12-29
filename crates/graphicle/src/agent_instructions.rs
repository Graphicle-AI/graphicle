//! The Graphicle section of a repository's AGENTS.md and CLAUDE.md
//! (`graphicle setup`, step 4): when agents should use the Graphicle tools,
//! between HTML comment markers that Markdown does not show. Its heading is
//! `## Graphicle`, never the graph engine's `## graphicle` marker, so the
//! engine's `graphicle graph <platform> uninstall` leaves it alone.
//!
//! The section is two lines under its heading: agents read the whole file
//! with every request, and the tools' own descriptions say the rest. Claude
//! Code alone does not need it (the server's instructions say when to call),
//! so setup adds none when it is the only agent connected. `setup --tools
//! all` writes 0.1.0's section instead ([`section_0_1_0`]), whichever agents
//! are connected.
//!
//! **Routing.** Every place an agent reads when to use Graphicle says the
//! same thing: the tools for where or how something works, for questions
//! across files or history and before changing unfamiliar code, and grep
//! for an exact identifier the agent already knows ([`ROUTING_WHEN`],
//! [`ROUTING_GREP`]). The places are this section, the session-start
//! context ([`SESSION_ROUTING`]), the server's instructions
//! ([`crate::api::ESSENTIAL_INSTRUCTIONS`] and the whole server's) and the
//! search tools' descriptions ([`crate::api::instead_of_grep`]). Each costs
//! tokens in every session, so each is a sentence or two.

/// When Graphicle's tools are the ones to call, as every routing text says
/// it.
pub const ROUTING_WHEN: &str = "for where or how something works, for questions across files or history, and before changing unfamiliar code";
/// When a text search is enough, as every routing text says it.
pub const ROUTING_GREP: &str = "for an exact identifier you already know, grep is enough";
/// The first line of the session-start context
/// ([`crate::store::Store::session_start_context`]), which Claude Code's and
/// Codex's session-start hooks print.
pub const SESSION_ROUTING: &str = "Graphicle: use its MCP tools (recall_project, query_graph) for where or how something works, for questions across files or history, and before changing unfamiliar code; for an exact identifier you already know, grep is enough. Answers cite file and lines.";

/// The first line of the section.
pub const START: &str =
    "<!-- graphicle:start (added by graphicle setup; graphicle disconnect removes it) -->";
/// The last line of the section.
pub const END: &str = "<!-- graphicle:end -->";

/// The section, markers included, without a final newline: the heading and
/// two lines, on when to call the tools that every connection publishes
/// (and when grep is enough) and what to run without them.
pub fn section() -> String {
    [
        START,
        "## Graphicle",
        "Use the `graphicle` MCP server for where or how something works, for questions across files or history, and before changing unfamiliar code: `recall_project` or `query_graph` with the question, then `get_node` and `get_neighbors` for one symbol; answers cite file and lines. For an exact identifier you already know, grep is enough.",
        "Without the server, run `graphicle context \"<question>\"` in a terminal.",
        END,
    ]
    .join("\n")
}

/// 0.1.0's section, markers included, without a final newline: what
/// `graphicle setup --tools all` writes, with the whole server's tools.
pub fn section_0_1_0() -> String {
    [
        START,
        "## Graphicle",
        "",
        "This repository is indexed by Graphicle: a code graph and memory of its code, documents, reviewed decisions and past agent sessions, with citations. Use its MCP tools (the `graphicle` server) before searching files by hand:",
        "",
        "- `recall_project` with the question, for how something works, where it is defined, what calls what, or why it was built this way. Answer from the excerpts it returns and cite their sources.",
        "- `query_graph` with the question to walk the code graph around it; `get_node`, `get_neighbors` and `shortest_path` for one symbol, its callers and callees, and how two symbols connect.",
        "- `read_project_source` to read a cited source past its excerpt, and `repository_files` to list paths.",
        "- `session_timeline` for what earlier agent sessions in this repository did.",
        "- `propose_memory`, when the server offers it, to keep a decision or procedure, quoting its sources word for word; a person reviews it before it is used.",
        "",
        "Without the tools, run `graphicle context \"<question>\"` in a terminal.",
        END,
    ]
    .join("\n")
}

/// CommonMark opening fenced code line (`0..=3` leading spaces, at least 3
/// `` ` `` or `~`, and backtick info strings contain no `` ` ``).
pub(crate) fn parse_fence_open(line: &str) -> Option<(char, usize)> {
    let line = line.trim_end_matches('\r');
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let mark = rest.chars().next().filter(|&c| c == '`' || c == '~')?;
    let run = rest.bytes().take_while(|&b| b as char == mark).count();
    if run < 3 {
        return None;
    }
    if mark == '`' && rest[run..].contains('`') {
        return None;
    }
    Some((mark, run))
}

/// Whether `line` closes a fenced code block opened with `(open_mark, open_run)`.
pub(crate) fn is_fence_close(line: &str, open_mark: char, open_run: usize) -> bool {
    let line = line.trim_end_matches('\r');
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let run = rest.bytes().take_while(|&b| b as char == open_mark).count();
    run >= open_run && rest[run..].trim().is_empty()
}

/// The lines `start..end` of the marked section in `lines`, ignoring markers
/// inside CommonMark fenced code blocks. A fence that is never closed hides
/// nothing: the section below it is still the section.
fn find(lines: &[&str]) -> Option<(usize, usize)> {
    match scan(lines, lines.len()) {
        Ok(found) => Some(found),
        Err(unclosed) => scan(lines, unclosed?).ok(),
    }
}

/// [`find`] with the fences opened before line `limit`; when the section is
/// not found, the line of a fence left open at the end.
fn scan(lines: &[&str], limit: usize) -> std::result::Result<(usize, usize), Option<usize>> {
    let mut fence: Option<(usize, char, usize)> = None;
    let mut start: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some((_, mark, run)) = fence {
            if is_fence_close(line, mark, run) {
                fence = None;
            }
            continue;
        }
        if i < limit
            && let Some((mark, run)) = parse_fence_open(line)
        {
            fence = Some((i, mark, run));
            continue;
        }
        if start.is_none() {
            if line.trim_start().starts_with("<!-- graphicle:start") {
                start = Some(i);
            }
        } else if let Some(start) = start
            && line.trim() == END
        {
            return Ok((start, i + 1));
        }
    }
    Err(fence.map(|(opened, ..)| opened))
}

/// Whether `text` holds the marked section.
pub fn present(text: &str) -> bool {
    find(&text.split('\n').collect::<Vec<_>>()).is_some()
}

/// `text` with the marked section's lines emptied, so that the other lines
/// keep their numbers: what a folder sync reads of AGENTS.md and CLAUDE.md
/// (Graphicle's own words are not the project's evidence).
pub fn blank(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let Some((start, end)) = find(&lines) else {
        return text.to_string();
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, line)| if (start..end).contains(&i) { "" } else { line })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a folder sync reads of AGENTS.md and CLAUDE.md: the text without
/// the marked section. A section that ends the file goes with the blank
/// line before it (as `disconnect` removes it), so a file setup appended to
/// reads exactly as before setup; one with lines after it reads as blank
/// lines ([`blank`]), so those lines keep their numbers.
pub fn for_sync(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let Some((_, end)) = find(&lines) else {
        return text.to_string();
    };
    if lines[end..].iter().all(|line| line.trim().is_empty()) {
        return remove(text, None).unwrap_or_else(|| text.to_string());
    }
    blank(text)
}

/// What [`upsert`] did.
#[derive(Debug, PartialEq)]
pub struct Upserted {
    /// The new text; `None` when the section is already there as it is.
    pub text: Option<String>,
    /// `added`, `updated` or `already set`.
    pub state: &'static str,
    /// Graphify's section, which the new one took the place of.
    pub replaced: Option<String>,
}

/// `text` with the Graphicle section: brought up to date where it is; else,
/// with `switch`, in the place of Graphify's `## graphify` section; else
/// added at the end after a blank line.
pub fn upsert(text: &str, switch: bool) -> Upserted {
    upsert_section(text, switch, &section())
}

/// [`upsert`] with the given section (such as [`section_0_1_0`]).
pub fn upsert_section(text: &str, switch: bool, section: &str) -> Upserted {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let new: Vec<&str> = section.split('\n').collect();
    if let Some((start, end)) = find(&lines) {
        if lines[start..end] == new[..] {
            return Upserted {
                text: None,
                state: "already set",
                replaced: None,
            };
        }
        lines.splice(start..end, new);
        return Upserted {
            text: Some(lines.join("\n")),
            state: "updated",
            replaced: None,
        };
    }
    if switch && let Some((start, end)) = crate::agent_detect::graphify_section(text) {
        let replaced = lines[start..end].join("\n");
        lines.splice(start..end, new);
        return Upserted {
            text: Some(lines.join("\n")),
            state: "added",
            replaced: Some(replaced),
        };
    }
    let mut out = text.to_string();
    if !out.trim().is_empty() {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    } else {
        out.clear();
    }
    out.push_str(section);
    out.push('\n');
    Upserted {
        text: Some(out),
        state: "added",
        replaced: None,
    }
}

/// `text` without the Graphicle section, with `replaced` (the Graphify
/// section it took the place of) back in its place; `None` when the section
/// is not there.
pub fn remove(text: &str, replaced: Option<&str>) -> Option<String> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let (mut start, end) = find(&lines)?;
    if let Some(replaced) = replaced {
        lines.splice(start..end, replaced.split('\n'));
        return Some(lines.join("\n"));
    }
    // The blank line before the section goes with it when, without the
    // section, it would double another blank line or end the file.
    if start > 0
        && lines[start - 1].trim().is_empty()
        && (end >= lines.len() || lines[end].trim().is_empty())
    {
        start -= 1;
    }
    lines.drain(start..end);
    Some(lines.join("\n"))
}

/// Whether a CLAUDE.md text imports AGENTS.md (`@AGENTS.md`), so that the
/// section in AGENTS.md reaches Claude Code already.
pub fn imports_agents(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim();
        line == "@AGENTS.md" || line == "@./AGENTS.md"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_is_added_once_and_its_removal_restores_the_text() {
        for original in ["", "# Agents\n\nRun tests with make.\n", "No newline"] {
            let added = upsert(original, false);
            assert_eq!(added.state, "added");
            let text = added.text.unwrap();
            assert!(
                present(&text) && text.ends_with(&format!("{END}\n")),
                "{text}"
            );
            let again = upsert(&text, false);
            assert_eq!(again.state, "already set");
            assert_eq!(again.text, None);
            let removed = remove(&text, None).unwrap();
            assert_eq!(removed.trim_end(), original.trim_end(), "{removed:?}");
        }
        // An older section is brought up to date in its place.
        let old = format!("# A\n\n{START}\n## Graphicle\nOld words.\n{END}\n\n## B\n");
        let updated = upsert(&old, false);
        assert_eq!(updated.state, "updated");
        let text = updated.text.unwrap();
        assert!(text.starts_with(&format!("# A\n\n{}", section())), "{text}");
        assert!(text.ends_with(&format!("{END}\n\n## B\n")), "{text}");
        assert!(remove("# Nothing here\n", None).is_none());
    }

    /// A fence the user never closed does not hide the section below it: it
    /// is not added again, and it can be removed.
    #[test]
    fn a_section_below_an_unclosed_fence_is_found() {
        for fence in ["```sh", "~~~"] {
            let text = format!("# Rules\n\n{fence}\nmake test\n");
            let once = upsert(&text, false).text.unwrap();
            assert_eq!(upsert(&once, false).state, "already set", "{once}");
            assert!(present(&once));
            assert_eq!(remove(&once, None).as_deref(), Some(text.as_str()));
        }
        // An example in a closed fence is still not the section.
        let example = format!("```md\n{}\n```\n\n```sh\nmake\n", section());
        assert!(!present(&example));
    }

    #[test]
    fn a_switch_takes_graphifys_place_and_gives_it_back() {
        let original =
            "# Project\n\n## graphify\n\nRun graphify query first.\n\n## Style\n\nTabs.\n";
        let switched = upsert(original, true);
        assert_eq!(switched.state, "added");
        assert_eq!(
            switched.replaced.as_deref(),
            Some("## graphify\n\nRun graphify query first.")
        );
        let text = switched.text.unwrap();
        assert!(!text.contains("## graphify"), "{text}");
        assert!(
            text.starts_with(&format!("# Project\n\n{}\n\n## Style\n", section())),
            "{text}"
        );
        assert_eq!(
            remove(&text, switched.replaced.as_deref()).unwrap(),
            original
        );
        // Without the switch, Graphify's section stays and ours is added.
        let kept = upsert(original, false).text.unwrap();
        assert!(kept.contains("## graphify") && present(&kept));
    }

    #[test]
    fn a_sync_reads_the_section_as_blank_lines() {
        let text = upsert("# Agents\n\nRun make test.\n", false).text.unwrap();
        let blanked = blank(&text);
        assert_eq!(blanked.lines().count(), text.lines().count());
        assert!(blanked.starts_with("# Agents\n\nRun make test.\n"));
        assert!(!blanked.contains("Graphicle"), "{blanked}");
        assert!(blank(&upsert("", false).text.unwrap()).trim().is_empty());
    }

    #[test]
    fn a_sync_reads_an_appended_section_as_the_file_before_it() {
        for original in ["# Agents\n\nRun make test.\n", "", "# Agents\n"] {
            let text = upsert(original, false).text.unwrap();
            assert_eq!(for_sync(&text), original, "{text}");
        }
        // A section with lines after it reads as blank lines.
        let text = format!("# A\n\n{}\n\n## Style\nTabs.\n", section());
        let read = for_sync(&text);
        assert_eq!(read.lines().count(), text.lines().count());
        assert!(read.ends_with("## Style\nTabs.\n") && !read.contains("Graphicle"));
        assert_eq!(for_sync("# Plain\n"), "# Plain\n");
    }

    #[test]
    fn the_section_is_a_heading_and_two_lines_naming_the_essential_tools() {
        let section = section();
        let lines: Vec<&str> = section.lines().collect();
        assert_eq!(lines, [START, "## Graphicle", lines[2], lines[3], END]);
        // The tools it names are in every connection, the essentials too.
        let named: Vec<&str> = regex::Regex::new(r"`([a-z_]+)`")
            .unwrap()
            .captures_iter(&section)
            .map(|found| found.get(1).unwrap().as_str())
            .filter(|name| *name != "graphicle")
            .collect();
        assert!(!named.is_empty(), "{section}");
        for name in named {
            assert!(crate::api::ESSENTIAL_TOOLS.contains(&name), "{name}");
        }
    }

    #[test]
    fn every_routing_text_says_when_to_call_and_when_grep_is_enough() {
        for text in [
            section(),
            SESSION_ROUTING.to_string(),
            crate::api::ESSENTIAL_INSTRUCTIONS.to_string(),
            crate::api::routing(true, true).unwrap(),
            crate::api::routing(false, true).unwrap(),
        ] {
            let text = text.to_lowercase();
            assert!(text.contains(ROUTING_WHEN), "{text}");
            assert!(text.contains(ROUTING_GREP), "{text}");
            assert!(!text.contains('\u{2014}'), "no em dash: {text}");
        }
        for name in ["recall_project", "query_graph", "get_node", "get_neighbors"] {
            let sentence = crate::api::instead_of_grep(name).unwrap();
            assert!(sentence.starts_with("Use it instead of grep"), "{name}");
        }
    }

    #[test]
    fn claude_md_importing_agents_md_is_recognized() {
        assert!(imports_agents("# Claude\n@AGENTS.md\n"));
        assert!(!imports_agents("See AGENTS.md for more.\n"));
    }
}
