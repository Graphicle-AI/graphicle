// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/export.py
//! Graphify's Obsidian vault and Canvas exports, including ownership manifests.
use crate::{
    Result, analyze,
    build::{self, Diagnostics},
    cluster::Communities,
    export::*,
    exporters::common::*,
    fsutil,
    graph::Graph,
    graph_algorithms, paths,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Default)]
pub struct VaultOptions {
    pub community_labels: BTreeMap<i64, Value>,
    pub cohesion: BTreeMap<i64, f64>,
    pub stem_limit: Option<i64>,
    pub community_stem_limit: Option<i64>,
}
fn is_clean_relative_path(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let path = Path::new(name);
    if path.is_absolute()
        || fsutil::is_unc_like(path)
        || paths::is_absolute_any_platform(Some(name))
        || name
            .split(['/', '\\'])
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    let mut comps = path.components();
    comps.next().is_some()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}
struct OwnedFiles<'a> {
    out: &'a Path,
    owned: BTreeSet<String>,
    written: Vec<String>,
    skipped: Vec<String>,
}
impl<'a> OwnedFiles<'a> {
    fn write(&mut self, name: &str, content: &str) -> Result<bool> {
        if !is_clean_relative_path(name) {
            return Err(format!("refusing invalid obsidian export path: {name}").into());
        }
        let target = self.out.join(name);
        let folder = target.parent().unwrap_or(self.out);
        // A folder of the vault that is a link (`.obsidian`) holds other
        // files than the vault's, whatever the manifest says: refuse it with an
        // error before checking whether `target` already exists.
        fsutil::own_output_folder(self.out, folder).map_err(crate::Error::from)?;
        paths::ensure_real_dir(folder).map_err(crate::Error::from)?;
        if fs::symlink_metadata(&target).is_ok() && !self.owned.contains(name) {
            self.skipped.push(name.into());
            return Ok(false);
        }
        paths::write_output_text_if_changed(&target, content)?;
        self.written.push(name.into());
        Ok(true)
    }
}
/// A node's label, else its id: a null, empty or missing label falls back
/// (Graphify 0.9.120).
fn node_label(graph: &Graph, i: usize) -> String {
    string(crate::export::label_or_id(
        graph.nodes[i].attributes.get("label"),
        &graph.nodes[i].id,
    ))
}
fn data_text(graph: &Graph, i: usize, key: &str) -> String {
    string(graph.nodes[i].attributes.get(key).unwrap_or(&json!("")))
}
/// The most common confidence of a node's edges; a directed graph counts
/// incoming edges too (Graphify 0.9.123, 707becd3); self-loops once.
fn dominant_confidence(graph: &Graph, i: usize) -> Value {
    let mut counts: Vec<(Value, usize)> = vec![];
    let incoming = if graph.directed {
        graph
            .in_edges(i)
            .into_iter()
            .filter(|(u, _, _)| *u != i)
            .collect()
    } else {
        vec![]
    };
    for (_, _, edge) in graph.out_edges(i).into_iter().chain(incoming) {
        // A null or empty confidence counts as EXTRACTED (Graphify 0.9.125,
        // c4ba0beb).
        let c = edge
            .attributes
            .get("confidence")
            .filter(|v| truth(v))
            .cloned()
            .unwrap_or(json!("EXTRACTED"));
        if let Some((_, n)) = counts.iter_mut().find(|(v, _)| *v == c) {
            *n += 1
        } else {
            counts.push((c, 1))
        }
    }
    counts.sort_by_key(|item| std::cmp::Reverse(item.1));
    counts
        .first()
        .map(|(v, _)| v.clone())
        .unwrap_or(json!("EXTRACTED"))
}
/// The text a tag or file name is made from: a null name is empty (so it
/// becomes `unnamed`), any other value its text (Graphify 0.9.125,
/// c4ba0beb).
fn tag_text(value: &Value) -> String {
    if value.is_null() {
        String::new()
    } else {
        string(value)
    }
}
pub fn to_obsidian(
    graph: &Graph,
    communities: &Communities,
    out: &Path,
    options: &VaultOptions,
    d: &mut Diagnostics,
) -> Result<usize> {
    paths::ensure_real_dir(out).map_err(crate::Error::from)?;
    let manifest = out.join(".graphicle_obsidian_manifest.json");
    let prior = (crate::stored_paths::present(&manifest) && !fsutil::is_link(&manifest))
        .then(|| fsutil::read_local(&manifest).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let owned = if let Some(prior) = prior {
        prior
            .get("files")
            .and_then(Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(Value::as_str)
                    .filter(|s| is_clean_relative_path(s))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    } else {
        adopt_pre_manifest_notes(out)
    };
    let mut files = OwnedFiles {
        out,
        owned,
        written: vec![],
        skipped: vec![],
    };
    let assign = assignments(graph, communities);
    let neighbors = graph_algorithms::neighbors(graph);
    let labels = &options.community_labels;
    let stem_limit = options
        .stem_limit
        .unwrap_or_else(|| paths::stem_filename_budget(out, DEDUP_SUFFIX_RESERVE, 200));
    let filenames = dedup_node_filenames(graph, |s| obsidian_safe_stem(s, stem_limit))?;
    let mut count = 0;
    for (i, n) in graph.nodes.iter().enumerate() {
        let label = node_label(graph, i);
        let community = community_name(assign[i], labels);
        let cname = tag_text(&community);
        let ftype = n.attributes.get("file_type").cloned().unwrap_or(json!(""));
        // File type and confidence pass through the same tag sanitizer as the
        // community tag, so a crafted value cannot break out of the YAML list
        // (Graphify 0.9.95, #4709). The four standard file types are unchanged.
        let ft = if truth(&ftype) {
            format!("graphicle/{}", obsidian_tag(&string(&ftype)))
        } else {
            "graphicle/document".into()
        };
        let tags = [
            ft,
            format!(
                "graphicle/{}",
                obsidian_tag(&string(&dominant_confidence(graph, i)))
            ),
            format!("community/{}", obsidian_tag(&cname)),
        ];
        let mut lines = vec![
            "---".into(),
            format!(
                "source_file: \"{}\"",
                yaml_str(n.attributes.get("source_file").unwrap_or(&json!("")))
            ),
            format!("type: \"{}\"", yaml_str(&ftype)),
            format!("community: \"{}\"", yaml_str(&community)),
        ];
        if let Some(location) = n.attributes.get("source_location").filter(|v| truth(v)) {
            lines.push(format!(
                "location: \"{}\"",
                yaml_str(&json!(string(location)))
            ))
        }
        lines.push("tags:".into());
        lines.extend(tags.iter().map(|t| format!("  - {t}")));
        lines.extend([
            "---".into(),
            String::new(),
            format!("# {label}"),
            String::new(),
        ]);
        let mut adjacent = neighbors[i].clone();
        if !adjacent.is_empty() {
            lines.push("## Connections".into());
            adjacent.sort_by_cached_key(|j| node_label(graph, *j));
            for j in adjacent {
                // One bullet per parallel edge, sorted by relation and
                // confidence so the note stays byte-stable (Graphify 0.9.96).
                let mut rows = build::edge_datas(graph, &n.id, &graph.nodes[j].id)?
                    .into_iter()
                    .map(|e| {
                        let relation = e.get("relation").map(string).unwrap_or_default();
                        let confidence = e
                            .get("confidence")
                            .map(string)
                            .unwrap_or_else(|| "EXTRACTED".into());
                        (relation, confidence)
                    })
                    .collect::<Vec<_>>();
                rows.sort();
                for (relation, confidence) in rows {
                    lines.push(format!(
                        "- [[{}]] - `{relation}` [{confidence}]",
                        filenames[j]
                    ));
                }
            }
            lines.push(String::new());
        }
        lines.push(
            tags.iter()
                .map(|s| format!("#{s}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        if files.write(&format!("{}.md", filenames[i]), &lines.join("\n"))? {
            count += 1
        }
    }
    let mut inter: BTreeMap<i64, Vec<(i64, usize)>> =
        communities.iter().map(|(c, _)| (*c, vec![])).collect();
    for (u, v, _) in graph.iter_edges() {
        if let (Some(a), Some(b)) = (assign[u], assign[v])
            && a != b
        {
            for (x, y) in [(a, b), (b, a)] {
                let row = inter.entry(x).or_default();
                if let Some((_, n)) = row.iter_mut().find(|(c, _)| *c == y) {
                    *n += 1
                } else {
                    row.push((y, 1))
                }
            }
        }
    }
    // `nx.all_neighbors`: predecessors count on a directed graph (0.9.123).
    let predecessors: Vec<Vec<usize>> = if graph.directed {
        (0..graph.nodes.len())
            .map(|i| graph.in_edges(i).into_iter().map(|(u, _, _)| u).collect())
            .collect()
    } else {
        vec![vec![]; graph.nodes.len()]
    };
    let reach = |i: usize| {
        neighbors[i]
            .iter()
            .chain(&predecessors[i])
            .filter_map(|j| assign[*j].filter(|c| Some(*c) != assign[i]))
            .collect::<BTreeSet<_>>()
            .len()
    };
    let comm_limit = options.community_stem_limit.unwrap_or_else(|| {
        paths::stem_filename_budget(
            out,
            DEDUP_SUFFIX_RESERVE + COMMUNITY_PREFIX.len() as i64,
            200,
        )
    });
    let mut community_files = BTreeMap::new();
    let mut used = BTreeSet::new();
    for (cid, _) in communities {
        let name = tag_text(&community_name(Some(*cid), labels));
        let base = format!(
            "{COMMUNITY_PREFIX}{}",
            obsidian_safe_stem(&name, comm_limit)
        );
        let mut candidate = base.clone();
        let mut n = 1;
        while used.contains(&candidate.to_lowercase()) {
            candidate = format!("{base}_{n}");
            n += 1
        }
        used.insert(candidate.to_lowercase());
        community_files.insert(*cid, candidate);
    }
    for (cid, all_members) in communities {
        let community = community_name(Some(*cid), labels);
        let cname = string(&community);
        let members = all_members
            .iter()
            .filter_map(|id| graph.node_index(id))
            .collect::<Vec<_>>();
        let size = members.len();
        let coh = options.cohesion.get(cid).copied();
        let mut lines = vec!["---".into(), "type: community".into()];
        if let Some(c) = coh {
            lines.push(format!("cohesion: {c:.2}"))
        }
        lines.extend([
            format!("members: {size}"),
            "---".into(),
            String::new(),
            format!("# {cname}"),
            String::new(),
        ]);
        if let Some(c) = coh {
            let desc = if c >= 0.7 {
                "tightly connected"
            } else if c >= 0.4 {
                "moderately connected"
            } else {
                "loosely connected"
            };
            lines.push(format!("**Cohesion:** {c:.2} - {desc}"))
        }
        lines.extend([
            format!("**Members:** {size} nodes"),
            String::new(),
            "## Members".into(),
        ]);
        let mut sorted = members.clone();
        sorted.sort_by_cached_key(|i| node_label(graph, *i));
        for i in sorted {
            let mut entry = format!("- [[{}]]", filenames[i]);
            for key in ["file_type", "source_file"] {
                if graph.nodes[i].attributes.get(key).is_some_and(truth) {
                    entry.push_str(&format!(" - {}", data_text(graph, i, key)))
                }
            }
            lines.push(entry)
        }
        lines.extend([
            String::new(),
            "## Live Query (requires Dataview plugin)".into(),
            String::new(),
            "```dataview".into(),
            format!(
                "TABLE source_file, type FROM #community/{}",
                obsidian_tag(&tag_text(&community))
            ),
            "SORT file.name ASC".into(),
            "```".into(),
            String::new(),
        ]);
        if let Some(cross) = inter.get(cid).filter(|v| !v.is_empty()) {
            lines.push("## Connections to other communities".into());
            let mut cross = cross.clone();
            cross.sort_by_key(|item| std::cmp::Reverse(item.1));
            for (other, n) in cross {
                let otherfile = community_files.get(&other).cloned().unwrap_or_else(|| {
                    format!(
                        "{COMMUNITY_PREFIX}{}",
                        obsidian_safe_stem(
                            &string(&community_name(Some(other), labels)),
                            comm_limit
                        )
                    )
                });
                lines.push(format!(
                    "- {n} edge{} to [[{otherfile}]]",
                    if n == 1 { "" } else { "s" }
                ));
            }
            lines.push(String::new());
        }
        let mut bridges = members
            .iter()
            .filter_map(|i| {
                let r = reach(*i);
                (r > 0).then_some((*i, analyze::degree(graph, *i), r))
            })
            .collect::<Vec<_>>();
        bridges.sort_by(|a, b| b.2.cmp(&a.2).then(b.1.cmp(&a.1)));
        bridges.truncate(5);
        if !bridges.is_empty() {
            lines.push("## Top bridge nodes".into());
            for (i, degree, reach) in bridges {
                lines.push(format!(
                    "- [[{}]] - degree {degree}, connects to {reach} {}",
                    filenames[i],
                    if reach == 1 {
                        "community"
                    } else {
                        "communities"
                    }
                ));
            }
        }
        if files.write(&format!("{}.md", community_files[cid]), &lines.join("\n"))? {
            count += 1
        }
    }
    let groups=labels.iter().map(|(c,label)|->Result<Value>{let label=tag_text(label);let color=COMMUNITY_COLORS[c.rem_euclid(10) as usize];Ok(json!({"query":format!("tag:#community/{}",obsidian_tag(&label)),"color":{"a":1,"rgb":u32::from_str_radix(color.trim_start_matches('#'),16).unwrap()}}))}).collect::<Result<Vec<_>>>()?;
    files.write(
        ".obsidian/graph.json",
        &json_text(&json!({"colorGroups":groups}), Some(2), true)?,
    )?;
    let written = files.written.iter().cloned().collect::<BTreeSet<_>>();
    let skipped = files.skipped.iter().cloned().collect::<BTreeSet<_>>();
    let mut pruned = 0;
    if fs::symlink_metadata(out).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir()) {
        for name in files
            .owned
            .difference(&written)
            .filter(|n| !skipped.contains(*n))
        {
            if !is_clean_relative_path(name) {
                continue;
            }
            let target = out.join(name);
            let Some(parent) = target.parent() else {
                continue;
            };
            if paths::verify_real_parent_chain(parent).is_err() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&target) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            match fs::remove_file(&target) {
                Ok(()) => pruned += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => pruned += 1,
                Err(_) => (),
            }
        }
    }
    if pruned > 0 {
        d.stderr.push(format!(
            "[graphicle] pruned {pruned} note(s) for nodes no longer in the graph"
        ))
    }
    let _ = paths::write_output_text(
        &manifest,
        &json_text(&json!({"files":written}), Some(2), true)?,
    );
    if !files.skipped.is_empty() {
        let mut shown = files
            .skipped
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if files.skipped.len() > 5 {
            shown.push_str(&format!(" (+{} more)", files.skipped.len() - 5))
        };
        d.stderr.push(format!("[graphicle] WARNING: skipped {} pre-existing file(s) graphicle did not create, to avoid overwriting your notes: {shown}. Export into an empty directory (or the default .graphicle/obsidian) to get the full vault.",files.skipped.len()));
    }
    Ok(count)
}
/// `_valid_canvas_weight` (Graphify 0.9.124, 24e1bb0e): an edge weight as
/// a finite float, 1.0 for anything else.
pub(crate) fn valid_canvas_weight(raw: &Value) -> f64 {
    let w = match raw {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    w.filter(|w| w.is_finite()).unwrap_or(1.0)
}
pub fn to_canvas(
    graph: &Graph,
    communities: &Communities,
    output: &Path,
    labels: &BTreeMap<i64, Value>,
    node_filenames: Option<&BTreeMap<String, String>>,
    stem_limit: Option<i64>,
) -> Result<()> {
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    paths::ensure_real_dir(parent).map_err(crate::Error::from)?;
    let limit = stem_limit.unwrap_or_else(|| {
        paths::stem_filename_budget(
            output.parent().unwrap_or(Path::new(".")),
            DEDUP_SUFFIX_RESERVE,
            200,
        )
    });
    let generated = if node_filenames.is_none() {
        Some(dedup_node_filenames(graph, |s| {
            obsidian_safe_stem(s, limit)
        })?)
    } else {
        None
    };
    let filenames = graph
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| {
            let name = if let Some(names) = node_filenames {
                names.get(&string(&n.id)).cloned()
            } else {
                Some(generated.as_ref().unwrap()[i].clone())
            };
            name.map(|name| (i, name))
        })
        .collect::<BTreeMap<_, _>>();
    let fallback = vec![(
        0,
        graph.nodes.iter().map(|n| json!(string(&n.id))).collect(),
    )];
    let communities = if communities.is_empty() && !graph.nodes.is_empty() {
        &fallback
    } else {
        communities
    };
    let count = communities.len();
    let cols = if count == 0 {
        1
    } else {
        (count as f64).sqrt().ceil() as usize
    };
    let rows = count.div_ceil(cols).max(1);
    let mut sorted = communities.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|(c, _)| *c);
    let mut sizes = BTreeMap::new();
    let mut grids = BTreeMap::new();
    let mut members = BTreeMap::new();
    for (cid, ids) in &sorted {
        let row = ids
            .iter()
            .filter_map(|id| graph.node_index(id))
            .filter(|i| filenames.contains_key(i))
            .collect::<Vec<_>>();
        let n = row.len();
        let inner = (n as f64).sqrt().ceil().max(1.0) as usize;
        let w = (220 * inner).max(600);
        let h = (100 * n.div_ceil(inner) + 120).max(400);
        sizes.insert(*cid, (w, h));
        grids.insert(*cid, inner);
        members.insert(*cid, row);
    }
    let mut widths = vec![0; cols];
    let mut heights = vec![0; rows];
    for (idx, (cid, _)) in sorted.iter().enumerate() {
        let (w, h) = sizes[cid];
        widths[idx % cols] = widths[idx % cols].max(w);
        heights[idx / cols] = heights[idx / cols].max(h)
    }
    let mut nodes = vec![];
    let mut edges = vec![];
    for (idx, (cid, _)) in sorted.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let gx = widths[..col].iter().sum::<usize>() + col * 80;
        let gy = heights[..row].iter().sum::<usize>() + row * 80;
        let (w, h) = sizes[cid];
        nodes.push(json!({"id":format!("g{cid}"),"type":"group","label":community_name(Some(*cid),labels),"x":gx,"y":gy,"width":w,"height":h,"color":(idx%6+1).to_string()}));
        let mut row = members[cid].clone();
        row.sort_by_cached_key(|i| node_label(graph, *i));
        for (j, i) in row.iter().enumerate() {
            let x = gx + 20 + (j % grids[cid]) * 200;
            let y = gy + 80 + (j / grids[cid]) * 80;
            nodes.push(json!({"id":format!("n_{}",string(&graph.nodes[*i].id)),"type":"file","file":format!("{}.md",filenames[i]),"x":x,"y":y,"width":180,"height":60}));
        }
    }
    let mut all = BTreeSet::new();
    for (_, ids) in communities {
        for id in ids {
            if let Some(i) = graph.node_index(id) {
                all.insert(i);
            }
        }
    }
    let mut weighted = vec![];
    for (u, v, e) in graph.iter_edges() {
        // JSON Canvas draws the arrowhead at toNode: use the stored direction.
        // A null or empty marker is no direction (Graphify 0.9.127,
        // e16d8889).
        let end = |marker: &str, i: usize| match e
            .attributes
            .get(marker)
            .filter(|m| !m.is_null() && m.as_str() != Some(""))
        {
            Some(id) => graph.node_index(id),
            None => Some(i),
        };
        let (Some(u), Some(v)) = (end("_src", u), end("_tgt", v)) else {
            continue;
        };
        if all.contains(&u) && all.contains(&v) {
            // A null, boolean, non-numeric or non-finite weight is 1.0, and
            // an empty relation or confidence takes the default (Graphify
            // 0.9.124, 24e1bb0e).
            let w = e.attributes.get("weight").map_or(1.0, valid_canvas_weight);
            let r = e
                .attributes
                .get("relation")
                .filter(|v| truth(v))
                .cloned()
                .unwrap_or(json!(""));
            let c = e
                .attributes
                .get("confidence")
                .filter(|v| truth(v))
                .cloned()
                .unwrap_or(json!("EXTRACTED"));
            let label = if truth(&r) {
                format!("{} [{}]", string(&r), string(&c))
            } else {
                format!("[{}]", string(&c))
            };
            weighted.push((w, u, v, label));
        }
    }
    weighted.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (_, u, v, label) in weighted.into_iter().take(200) {
        let u = string(&graph.nodes[u].id);
        let v = string(&graph.nodes[v].id);
        edges.push(json!({"id":format!("e_{u}_{v}"),"fromNode":format!("n_{u}"),"toNode":format!("n_{v}"),"label":label}));
    }
    paths::write_output_json(output, &json!({"nodes":nodes,"edges":edges}), Some(2), true)
        .map_err(crate::Error::from)
}
