// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/wiki.py
//! Graph wiki articles, source audits, portable links and complete exports.

#[derive(Clone, Copy)]
pub struct ArticleContext<'a> {
    pub labels: &'a Map<String, Value>,
    pub mapping: &'a [Option<String>],
    /// The slug of each community's article by community id, and of each
    /// god node's article by node id: body links resolve by id, since labels
    /// can repeat (Graphify 0.9.119).
    pub community_slugs: &'a Map<String, Value>,
    pub god_slugs: &'a Map<String, Value>,
}
fn slug_of(slugs: &Map<String, Value>, key: &str) -> Option<String> {
    slugs.get(key).filter(|v| !v.is_null()).map(display)
}
use crate::{Result, analyze, graph::Graph, paths, python_compat};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};
pub const SLUG_SUFFIX_RESERVE: i64 = 5;
type Communities = Vec<(String, Vec<usize>)>;
fn text(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or_else(|| "TypeError: expected string".into())
}
fn display(v: &Value) -> String {
    python_compat::string(v)
}
/// A label that may be null or not text, as a string: null is empty (the
/// file name and the link then read "unnamed"), anything else its text
/// (Graphify 0.9.131, #6149).
fn label_text(v: &Value) -> String {
    if v.is_null() {
        String::new()
    } else {
        display(v)
    }
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(v) => *v,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
fn object(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| "TypeError: expected mapping".into())
}
fn optional_object(v: Option<&Value>) -> Result<Map<String, Value>> {
    v.filter(|v| truthy(v))
        .map(|v| object(v).cloned())
        .transpose()
        .map(|m| m.unwrap_or_default())
}
/// A node's label as article text: a null or empty label reads "unnamed",
/// as its file name does (Graphify 0.9.131, #6149); no label at all is the
/// node's id.
fn label(g: &Graph, n: usize) -> String {
    match g.nodes[n].attributes.get("label") {
        None => display(&g.nodes[n].id),
        Some(v) if v.is_null() || display(v).is_empty() => "unnamed".into(),
        Some(v) => display(v),
    }
}
/// A community's label: a missing, null or empty one is `Community <cid>`;
/// a number (even 0) is kept as text (Graphify 0.9.131, #6149).
fn community_label(labels: &Map<String, Value>, cid: &str) -> Result<String> {
    Ok(match labels.get(cid) {
        Some(v) if !v.is_null() && !display(v).is_empty() => display(v),
        _ => format!("Community {cid}"),
    })
}
pub fn safe_filename(name: &str, limit: i64) -> String {
    let s = name
        .replace('/', "-")
        .replace(' ', "_")
        .replace(':', "-")
        .chars()
        .filter(|c| !matches!(c, '(' | ')'))
        .map(|c| {
            if "<>:\"/\\|?*#%".contains(c) || c <= '\x1f' || c == '\x7f' {
                '_'
            } else {
                c
            }
        })
        .collect::<String>();
    let s = s.trim_matches(['.', ' ']);
    if s.is_empty() {
        return "unnamed".into();
    }
    // UTF-8 bytes, as NAME_MAX counts them (Graphify 0.9.123, d8559ca0); a
    // character split by the cut is dropped.
    let mut end = if limit < 0 {
        s.len().saturating_sub(limit.unsigned_abs() as usize)
    } else {
        s.len().min(limit as usize)
    };
    while !s.is_char_boundary(end) {
        end -= 1
    }
    if end == 0 {
        "_".into()
    } else {
        s[..end].into()
    }
}
pub fn md_link(label: &str, resolver: &Map<String, Value>) -> Result<String> {
    Ok(md_link_to(
        label,
        resolver
            .get(label)
            .filter(|v| !v.is_null())
            .map(display)
            .as_deref(),
    ))
}
/// `[label](slug.md)` for an already-known slug; plain text when there is no
/// article. The index links each row by the slug its article was written
/// under, not by a label lookup that collapses same-labelled articles onto
/// the first one registered (#3032/#3033, Graphify 0.9.88).
pub fn md_link_to(label: &str, slug: Option<&str>) -> String {
    // An unlabelled article links with the same fallback text as its file
    // name (Graphify 0.9.131, #6149).
    let label = if label.is_empty() { "unnamed" } else { label };
    let shown = label.replace('[', "\\[").replace(']', "\\]");
    match slug {
        Some(slug) => format!("[{shown}]({slug}.md)"),
        None => shown,
    }
}
fn node_mapping(g: &Graph, v: Option<&Value>) -> Result<Vec<Option<String>>> {
    let mut out = vec![None; g.nodes.len()];
    if let Some(v) = v.filter(|v| truthy(v)) {
        for (k, cid) in object(v)? {
            if let Some(i) = g.node_index(&json!(k))
                && !cid.is_null()
            {
                out[i] = Some(display(cid));
            }
        }
    }
    Ok(out)
}
/// `_incident_edges` (Graphify 0.9.118, #5369): each edge incident to
/// `nodes` once, parallel ones included: on a directed graph the outgoing
/// edges, then the incoming ones from outside `nodes`.
fn incident_edges<'g>(
    g: &'g Graph,
    nodes: &[usize],
) -> Vec<(usize, usize, &'g crate::graph::Edge)> {
    let selected = nodes.iter().copied().collect::<HashSet<_>>();
    let mut out = vec![];
    let mut visited = HashSet::new();
    for &n in nodes {
        for (u, v, e) in g.out_edges(n) {
            // An undirected edge is reported from its first endpoint only.
            if !g.directed && visited.contains(&v) {
                continue;
            }
            out.push((u, v, e));
        }
        visited.insert(n);
    }
    if g.directed {
        for &n in nodes {
            out.extend(
                g.in_edges(n)
                    .into_iter()
                    .filter(|(u, _, _)| !selected.contains(u)),
            );
        }
    }
    out
}
/// The other communities the incident edges reach, by community id, most
/// shared connections first.
fn cross_community_ids(
    g: &Graph,
    nodes: &[usize],
    cid: &str,
    mapping: &[Option<String>],
) -> Vec<(String, usize)> {
    let selected = nodes.iter().copied().collect::<HashSet<_>>();
    let mut counts: Vec<(String, usize)> = Vec::new();
    for (u, v, _) in incident_edges(g, nodes) {
        let other = if selected.contains(&u) { v } else { u };
        if let Some(other_cid) = &mapping[other]
            && other_cid != cid
        {
            if let Some((_, n)) = counts.iter_mut().find(|(c, _)| c == other_cid) {
                *n += 1;
            } else {
                counts.push((other_cid.clone(), 1));
            }
        }
    }
    counts.sort_by_key(|item| std::cmp::Reverse(item.1));
    counts
}
pub fn cross_community_links(
    g: &Graph,
    nodes: &[usize],
    cid: &str,
    labels: &Map<String, Value>,
    mapping: &[Option<String>],
) -> Result<Vec<(String, usize)>> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for (other, n) in cross_community_ids(g, nodes, cid, mapping) {
        let lab = community_label(labels, &other)?;
        if let Some((_, total)) = counts.iter_mut().find(|(l, _)| *l == lab) {
            *total += n;
        } else {
            counts.push((lab, n));
        }
    }
    counts.sort_by_key(|item| std::cmp::Reverse(item.1));
    Ok(counts)
}
pub fn community_article(
    g: &Graph,
    cid: &str,
    nodes: &[usize],
    name: &str,
    context: ArticleContext<'_>,
    cohesion: Option<f64>,
) -> Result<String> {
    let ArticleContext {
        labels,
        mapping,
        community_slugs,
        ..
    } = context;

    let mut top = nodes.to_vec();
    top.sort_by_key(|n| std::cmp::Reverse(analyze::degree(g, *n)));
    top.truncate(25);
    let cross = cross_community_ids(g, nodes, cid, mapping);
    // Every incident edge, incoming ones on a directed graph too (Graphify
    // 0.9.118, #5369).
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for (_, _, e) in incident_edges(g, nodes) {
        let conf = e
            .attributes
            .get("confidence")
            .map(display)
            .unwrap_or("EXTRACTED".into());
        *counts.entry(conf).or_default() += 1;
    }
    let total = counts.values().sum::<usize>().max(1);
    let mut sources = BTreeSet::new();
    for &n in nodes {
        if let Some(v) = g.nodes[n]
            .attributes
            .get("source_file")
            .filter(|v| truthy(v))
        {
            sources.insert(text(v)?.to_string());
        }
    }
    let mut lines = vec![
        format!("# {name}"),
        "".into(),
        format!(
            "> {} nodes{}",
            nodes.len(),
            cohesion
                .map(|c| format!(" · cohesion {c:.2}"))
                .unwrap_or_default()
        ),
        "".into(),
        "## Key Concepts".into(),
        "".into(),
    ];
    for &n in &top {
        let src = g.nodes[n].attributes.get("source_file");
        lines.push(format!(
            "- **{}** ({} connections){}",
            label(g, n),
            analyze::degree(g, n),
            src.filter(|v| truthy(v))
                .map(|v| format!(" — `{}`", display(v)))
                .unwrap_or_default()
        ));
    }
    if nodes.len() > top.len() {
        lines.push(format!(
            "- *... and {} more nodes in this community*",
            nodes.len() - top.len()
        ));
    }
    lines.extend(["".into(), "## Relationships".into(), "".into()]);
    if cross.is_empty() {
        lines.push("- No strong cross-community connections detected".into());
    } else {
        for (other, n) in cross.into_iter().take(12) {
            let l = community_label(labels, &other)?;
            lines.push(format!(
                "- {} ({n} shared connections)",
                md_link_to(&l, slug_of(community_slugs, &other).as_deref())
            ));
        }
    }
    lines.push("".into());
    if !sources.is_empty() {
        lines.extend(["## Source Files".into(), "".into()]);
        lines.extend(sources.iter().take(20).map(|s| format!("- `{s}`")));
        lines.push("".into());
    }
    lines.extend(["## Audit Trail".into(), "".into()]);
    for conf in ["EXTRACTED", "INFERRED", "AMBIGUOUS"] {
        let n = counts.get(conf).copied().unwrap_or(0);
        let pct = (n as f64 / total as f64 * 100.0).round_ties_even() as i64;
        lines.push(format!("- {conf}: {n} ({pct}%)"));
    }
    lines.extend(["".into(), "---".into(), "".into(), footer()]);
    Ok(lines.join("\n"))
}
/// The navigation footer links the catalog by its fixed filename, not through
/// the label resolver, so an article whose own label is "index" resolves to its
/// own (deduplicated) file instead of the catalog (0.9.72, #3818).
fn footer() -> String {
    "*Part of the Graphicle knowledge wiki. See [index](index.md) to navigate.*".into()
}
pub fn god_node_article(g: &Graph, n: usize, context: ArticleContext<'_>) -> Result<String> {
    let ArticleContext {
        labels,
        mapping,
        community_slugs,
        god_slugs,
    } = context;
    let src = g.nodes[n]
        .attributes
        .get("source_file")
        .map(display)
        .unwrap_or_default();
    let mut lines = vec![
        format!("# {}", label(g, n)),
        "".into(),
        format!(
            "> God node · {} connections · `{src}`",
            analyze::degree(g, n)
        ),
        "".into(),
    ];
    if let Some(cid) = &mapping[n] {
        let name = community_label(labels, cid)?;
        lines.extend([
            format!(
                "**Community:** {}",
                md_link_to(&name, slug_of(community_slugs, cid).as_deref())
            ),
            "".into(),
        ]);
    }
    let mut by_relation: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Every incident edge, parallel and (on a directed graph) incoming ones
    // included (Graphify 0.9.101, 1954192a; 0.9.118, #5369).
    let mut connections = incident_edges(g, &[n])
        .into_iter()
        .map(|(u, v, e)| (if u == n { v } else { u }, u != n, e))
        .collect::<Vec<_>>();
    connections.sort_by_key(|(other, _, _)| std::cmp::Reverse(analyze::degree(g, *other)));
    for (other, incoming, edge) in connections {
        {
            let relation = edge
                .attributes
                .get("relation")
                .map(display)
                .unwrap_or("related".into());
            let conf = edge.attributes.get("confidence");
            let suffix = conf
                .filter(|v| truthy(v))
                .map(|c| format!(" `{}`", display(c)))
                .unwrap_or_default();
            by_relation.entry(relation).or_default().push(format!(
                "{}{suffix}{}",
                md_link_to(
                    &label(g, other),
                    slug_of(god_slugs, &python_compat::string(&g.nodes[other].id)).as_deref()
                ),
                // On a directed graph an entry where this node is the
                // target is marked, so a `calls` is not read backwards
                // (Graphify 0.9.118, #5369).
                if g.directed && incoming {
                    " _(incoming)_"
                } else {
                    ""
                }
            ));
        }
    }
    lines.extend(["## Connections by Relation".into(), "".into()]);
    for (rel, targets) in by_relation {
        lines.push(format!("### {rel}"));
        lines.extend(targets.iter().take(20).map(|t| format!("- {t}")));
        if targets.len() > 20 {
            lines.push(format!(
                "- *…and {} more `{rel}` connection(s) not listed (lowest-degree first to go)*",
                targets.len() - 20
            ));
        }
        lines.push("".into());
    }
    lines.extend(["---".into(), "".into(), footer()]);
    Ok(lines.join("\n"))
}
/// `community_slugs` is keyed by community id, `god_articles` holds `(node id, slug)`
/// in write order (a later duplicate node id wins, like Python's `dict(god_articles)`).
pub fn index_md(
    communities: &[(String, usize)],
    labels: &Map<String, Value>,
    gods: &[Value],
    total_nodes: usize,
    total_edges: usize,
    community_slugs: &Map<String, Value>,
    god_articles: &[(Value, String)],
) -> Result<String> {
    let god_slug = |id: Option<&Value>| -> Option<&str> {
        let id = id?;
        god_articles
            .iter()
            .rev()
            .find(|(nid, _)| nid == id)
            .map(|(_, slug)| slug.as_str())
    };
    let mut lines=vec!["# Knowledge Graph Index".into(),"".into(),"> Auto-generated by Graphicle. Start here — read community articles for context, then drill into god nodes for detail.".into(),"".into(),format!("**{total_nodes} nodes · {total_edges} edges · {} communities**",communities.len()),"".into(),"---".into(),"".into(),"## Communities".into(),"(sorted by size, largest first)".into(),"".into()];
    let mut ordered = communities.to_vec();
    ordered.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (cid, n) in ordered {
        let slug = community_slugs
            .get(&cid)
            .filter(|v| !v.is_null())
            .map(display);
        lines.push(format!(
            "- {} — {n} nodes",
            md_link_to(&community_label(labels, &cid)?, slug.as_deref())
        ));
    }
    lines.push("".into());
    if !gods.is_empty() {
        lines.extend([
            "## God Nodes".into(),
            "(most connected concepts — the load-bearing abstractions)".into(),
            "".into(),
        ]);
        for n in gods {
            lines.push(format!(
                "- {} — {} connections",
                md_link_to(
                    &label_text(n.get("label").ok_or("KeyError: label")?),
                    god_slug(n.get("id"))
                ),
                display(n.get("degree").ok_or("KeyError: degree")?)
            ));
        }
        lines.push("".into());
    }
    lines.extend(["---".into(), "".into(), "*Generated by Graphicle*".into()]);
    Ok(lines.join("\n"))
}
pub fn to_wiki(
    g: &Graph,
    raw_communities: &Value,
    out: &Path,
    labels: &Map<String, Value>,
    cohesion: &Map<String, Value>,
    gods: &[Value],
) -> Result<(usize, Vec<String>)> {
    crate::paths::ensure_real_dir(out).map_err(crate::Error::from)?;
    let raw = object(raw_communities)?;
    if raw.is_empty() {
        return Err(format!("communities dict is empty — refusing to clear wiki/. Run `{0} extract .` or `{0} cluster-only .` first.", crate::cli::program()).into());
    }
    let mut original = 0;
    let mut kept = 0;
    let mut communities: Communities = Vec::new();
    for (cid, ns) in raw {
        let ns = ns.as_array().ok_or("Expected community nodes")?;
        original += ns.len();
        let nodes = ns
            .iter()
            .filter_map(|n| g.node_index(n))
            .collect::<Vec<_>>();
        kept += nodes.len();
        if !nodes.is_empty() {
            communities.push((cid.clone(), nodes));
        }
    }
    let mut warnings = Vec::new();
    if kept < original {
        warnings.push(format!(
            "wiki: dropped {} stale node ID(s) not in graph ({} communities remaining)",
            original - kept,
            communities.len()
        ));
    }
    if communities.is_empty() {
        return Err(format!("all community node IDs are stale — none exist in the graph. Re-run `{} extract .` to regenerate .graphicle_analysis.json.", crate::cli::program()).into());
    }
    let mut mapping = vec![None; g.nodes.len()];
    for (cid, ns) in &communities {
        for &n in ns {
            mapping[n] = cid.clone().into();
        }
    }
    let limit = paths::stem_filename_budget(out, SLUG_SUFFIX_RESERVE, 200);
    // "index" is reserved for the catalog written below: an article slugged
    // "index" (a community named after an `index()` hub, an `Index` god node
    // on a case-insensitive filesystem) would otherwise be overwritten by it.
    let mut used = HashSet::from(["index".to_string()]);
    let mut unique = |base: String| {
        let mut slug = base.clone();
        let mut n = 2;
        // Folded with casefold, the rule the orphan sweep below indexes the
        // written names with: `Straße` and `STRASSE` lower-case apart but fold
        // together, so both slugs were allocated and the sweep removed one
        // current article (Graphify 0.9.105, #5087).
        while used.contains(&crate::dedup_strings::casefold(&slug)) {
            slug = format!("{base}_{n}");
            n += 1;
        }
        used.insert(crate::dedup_strings::casefold(&slug));
        slug
    };
    // Body links resolve by community and node id, since labels can repeat
    // (Graphify 0.9.119).
    let mut community_slug_map = Map::new();
    let mut community_slugs = Vec::new();
    for (cid, _) in &communities {
        let name = community_label(labels, cid)?;
        let slug = unique(safe_filename(&name, limit));
        community_slug_map.insert(cid.clone(), json!(&slug));
        community_slugs.push(slug);
    }
    let mut god_articles = Vec::new();
    let mut god_slug_map = Map::new();
    for data in gods {
        if truthy(&data["id"])
            && let Some(n) = g.node_index(&data["id"])
        {
            let name = label_text(data.get("label").ok_or("KeyError: label")?);
            let slug = unique(safe_filename(&name, limit));
            god_slug_map.insert(python_compat::string(&g.nodes[n].id), json!(&slug));
            god_articles.push((n, slug));
        }
    }
    let context = ArticleContext {
        labels,
        mapping: &mapping,
        community_slugs: &community_slug_map,
        god_slugs: &god_slug_map,
    };
    let mut produced = HashSet::new();
    let mut write = |name: &str, text: String| -> Result<()> {
        let name = format!("{name}.md");
        paths::write_output_text_if_changed(&out.join(&name), &text)?;
        produced.insert(name);
        Ok(())
    };
    for ((cid, ns), slug) in communities.iter().zip(&community_slugs) {
        let score = cohesion
            .get(cid)
            .filter(|v| !v.is_null())
            .map(|v| v.as_f64().ok_or("TypeError: cohesion"))
            .transpose()?;
        write(
            slug,
            community_article(g, cid, ns, &community_label(labels, cid)?, context, score)?,
        )?;
    }
    for (n, slug) in &god_articles {
        write(slug, god_node_article(g, *n, context)?)?;
    }
    write(
        "index",
        index_md(
            &communities
                .iter()
                .map(|(c, n)| (c.clone(), n.len()))
                .collect::<Vec<_>>(),
            labels,
            gods,
            g.nodes.len(),
            g.edge_count(),
            &communities
                .iter()
                .zip(&community_slugs)
                .map(|((cid, _), slug)| (cid.clone(), json!(slug)))
                .collect(),
            &god_articles
                .iter()
                .map(|(n, slug)| (g.nodes[*n].id.clone(), slug.clone()))
                .collect::<Vec<_>>(),
        )?,
    )?;
    // Publish every replacement before removing obsolete generated pages.
    // Names are compared case-folded, and a case-only relabel is settled
    // before judging (Graphify 0.9.97, #4508): on a case-insensitive file
    // system the entry keeps its old case and holds this run's content, so it
    // is renamed through a temporary name; on a case-sensitive one the old
    // entry is a stale twin of the file just written, so it is removed.
    // Sorted, so the survivor is deterministic if the fold is ever not
    // one-to-one (Graphify 0.9.105, #5087).
    let mut sorted_produced = produced.iter().collect::<Vec<_>>();
    sorted_produced.sort();
    let produced_by_fold: std::collections::HashMap<String, &String> = sorted_produced
        .into_iter()
        .map(|name| (crate::dedup_strings::casefold(name), name))
        .collect();
    if std::fs::symlink_metadata(out).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
        return Err(format!(
            "refusing symlink or non-directory wiki output: {}",
            out.display()
        )
        .into());
    }
    let entries = std::fs::read_dir(out)?.collect::<std::io::Result<Vec<_>>>()?;
    for entry in entries {
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.ends_with(".md") {
            continue;
        }
        // Never delete a file this run wrote, even if the slug rule and the
        // fold drift apart again (Graphify 0.9.105, #5087).
        if produced.contains(name.as_ref()) {
            continue;
        }
        let entry_path = out.join(entry.file_name());
        if !std::fs::symlink_metadata(&entry_path)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
        {
            continue;
        }
        // Only an earlier run's article: a note of the user's stays, where
        // upstream removes every other `.md` file of the folder.
        if !is_article(&entry_path) {
            continue;
        }
        match produced_by_fold.get(&crate::dedup_strings::casefold(&name)) {
            None => std::fs::remove_file(&entry_path)?,
            Some(wanted) if wanted.as_str() != name => {
                let target = out.join(wanted.as_str());
                if !crate::fsutil::is_link(&target)
                    && target.exists()
                    && !same_entry(&target, &entry_path)
                {
                    std::fs::remove_file(&entry_path)?;
                } else {
                    let temp = out.join(format!(
                        ".{wanted}.{}.{}.case-tmp",
                        std::process::id(),
                        rand::random::<u64>()
                    ));
                    if crate::fsutil::is_link(&temp) {
                        std::fs::remove_file(&temp)?;
                    }
                    std::fs::rename(&entry_path, &temp)?;
                    std::fs::rename(&temp, &target)?;
                }
            }
            Some(_) => {}
        }
    }
    Ok((communities.len() + god_articles.len(), warnings))
}
/// Whether a file ends as the articles written here do (and as Graphify's
/// do): `*Part of the ... knowledge wiki. See [index](index.md) to navigate.*`.
/// A link or a file that cannot be read is none.
fn is_article(path: &Path) -> bool {
    crate::fsutil::read_text_no_follow(path).is_ok_and(|text| {
        text.trim_end().lines().next_back().is_some_and(|line| {
            line.starts_with("*Part of the ") && line.contains(" knowledge wiki. See ")
        })
    })
}
/// `Path.samefile`: both paths name one file.
fn same_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(a), Ok(b)) => {
                !a.file_type().is_symlink()
                    && !b.file_type().is_symlink()
                    && a.dev() == b.dev()
                    && a.ino() == b.ino()
            }
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        if crate::fsutil::is_link(a) || crate::fsutil::is_link(b) {
            return false;
        }
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}
pub fn dispatch(r: &Value) -> Result<Value> {
    let op = r["operation"].as_str().unwrap_or("");
    if op == "wiki.safe_name" {
        return Ok(json!(safe_filename(
            text(&r["name"])?,
            r["limit"].as_i64().unwrap_or(200)
        )));
    }
    let resolver = optional_object(r.get("resolver"))?;
    // Article body links by id (Graphify 0.9.119).
    let community_slugs = optional_object(r.get("community_slugs"))?;
    let god_slugs = optional_object(r.get("god_slugs"))?;
    if op == "wiki.link" {
        return Ok(json!(md_link(text(&r["label"])?, &resolver)?));
    }
    let labels = optional_object(r.get("labels").or_else(|| r.get("community_labels")))?;
    let empty = vec![];
    let gods = r
        .get("god_nodes_data")
        .filter(|v| truthy(v))
        .map(|v| v.as_array().ok_or("Expected gods"))
        .transpose()?
        .unwrap_or(&empty);
    if op == "wiki.index" {
        let communities = object(&r["communities"])?
            .iter()
            .map(|(cid, ns)| Ok((cid.clone(), ns.as_array().ok_or("Expected nodes")?.len())))
            .collect::<Result<Vec<_>>>()?;
        let god_articles = r
            .get("god_articles")
            .filter(|v| !v.is_null())
            .map(|v| v.as_array().ok_or("Expected god_articles"))
            .transpose()?
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        let pair = row.as_array().filter(|p| p.len() == 2);
                        let pair = pair.ok_or("Expected (node id, slug) pairs")?;
                        Ok((pair[0].clone(), text(&pair[1])?.to_owned()))
                    })
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        return Ok(json!(index_md(
            &communities,
            &labels,
            gods,
            r["total_nodes"].as_u64().ok_or("Expected total_nodes")? as usize,
            r["total_edges"].as_u64().ok_or("Expected total_edges")? as usize,
            &optional_object(r.get("community_slugs"))?,
            &god_articles,
        )?));
    }
    let mut g = Graph::from_node_link(&r["graph"], "links")?;
    if let Some(order) = r.get("neighbor_order") {
        g.restore_neighbor_order(order)?;
    }
    let mapping = node_mapping(&g, r.get("node_community"))?;
    match op {
        "wiki.write" => {
            let (n, w) = to_wiki(
                &g,
                &r["communities"],
                Path::new(text(&r["output_dir"])?),
                &labels,
                &optional_object(r.get("cohesion"))?,
                gods,
            )?;
            Ok(json!({"count":n,"warnings":w}))
        }
        "wiki.god" => Ok(json!(god_node_article(
            &g,
            g.node_index(&r["nid"]).ok_or("KeyError: node")?,
            ArticleContext {
                labels: &labels,
                mapping: &mapping,
                community_slugs: &community_slugs,
                god_slugs: &god_slugs,
            },
        )?)),
        "wiki.cross" | "wiki.community" => {
            let ns = r["nodes"]
                .as_array()
                .ok_or("Expected nodes")?
                .iter()
                .map(|n| {
                    g.node_index(n)
                        .ok_or_else(|| crate::Error::invalid("KeyError: node"))
                })
                .collect::<Result<Vec<_>>>()?;
            let cid = display(
                r.get("cid")
                    .or_else(|| r.get("own_cid"))
                    .ok_or("Expected cid")?,
            );
            if op == "wiki.cross" {
                Ok(json!(cross_community_links(
                    &g, &ns, &cid, &labels, &mapping
                )?))
            } else {
                Ok(json!(community_article(
                    &g,
                    &cid,
                    &ns,
                    text(&r["label"])?,
                    ArticleContext {
                        labels: &labels,
                        mapping: &mapping,
                        community_slugs: &community_slugs,
                        god_slugs: &god_slugs,
                    },
                    r["cohesion"].as_f64()
                )?))
            }
        }
        _ => Err("Unknown wiki operation".into()),
    }
}
