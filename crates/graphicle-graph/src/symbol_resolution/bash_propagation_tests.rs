//! The caller-variable propagation of `propagate_bash_var_sources` (a work
//! list with candidate sets capped at two, [`bash_incoming`]) binds exactly
//! what the earlier fixed-point sweep bound, on generated script graphs:
//! chains, diamonds, cycles, conflicting folders, blocked variables and
//! callers that never name the variable.
use super::*;

/// The sweep `propagate_bash_var_sources` used before the work list: for
/// each variable, every target takes the folders of every line loading it
/// until nothing changes. Kept only as the reference for these tests.
fn bash_incoming_fixed_point(
    active: &BashActive<'_>,
    needed: &BTreeSet<String>,
    identity: &mut dyn FnMut(&str) -> Option<PathBuf>,
) -> BashIncoming {
    let mut incoming: BashIncoming = HashMap::new();
    for var in needed {
        let mut changed = true;
        while changed {
            changed = false;
            for (target, loaders) in active {
                let mut added: Vec<Option<PathBuf>> = vec![];
                for (loader, (bases, blocked)) in loaders {
                    if let Some(base) = bases.get(var) {
                        added.push(identity(base.as_str()));
                    } else if blocked.contains(var) {
                        added.push(None);
                    } else if let Some(set) = incoming.get(loader).and_then(|vars| vars.get(var)) {
                        added.extend(set.iter().cloned());
                    }
                }
                let current = incoming
                    .entry(target.clone())
                    .or_default()
                    .entry(var.clone())
                    .or_default();
                let before = current.len();
                current.extend(added);
                if current.len() != before {
                    changed = true;
                }
            }
        }
    }
    incoming
}

/// What a line reads from a set: nothing, exactly one folder (or blocked),
/// or more than one.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Decision {
    One(Option<PathBuf>),
    Many,
}

fn decisions(incoming: &BashIncoming) -> BTreeMap<(String, String), Decision> {
    let mut out = BTreeMap::new();
    for (target, vars) in incoming {
        for (var, set) in vars {
            let decision = match set.len() {
                0 => continue,
                1 => Decision::One(set.iter().next().unwrap().clone()),
                _ => Decision::Many,
            };
            out.insert((target.clone(), var.clone()), decision);
        }
    }
    out
}

/// A small deterministic generator (64-bit linear congruential).
struct Lcg(u64);
impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % n
    }
}

const VARS: [&str; 2] = ["ROOT", "LIB"];
const OUTSIDE: &str = "/graphicle-outside-the-scan-root/lib";

/// A tree of `count` script folders `d<k>/s.sh` (file id `s<k>`).
struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ids: HashMap<PathBuf, String>,
}
fn tree(count: usize) -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let root = fsutil::resolve_missing(dir.path()).unwrap();
    let mut ids = HashMap::new();
    for k in 0..count {
        let folder = root.join(format!("d{k}"));
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("s.sh");
        std::fs::write(&script, "true\n").unwrap();
        ids.insert(fsutil::resolve_missing(&script).unwrap(), format!("s{k}"));
    }
    Tree {
        _dir: dir,
        root,
        ids,
    }
}
impl Tree {
    fn base(&self, k: usize) -> String {
        fsutil::path_string(&self.root.join(format!("d{k}")))
    }
}

/// One `source` line's state, as `(var, base)` gives and blocked names.
fn site(gives: &[(&str, &str)], blocks: &[&str]) -> BashSite {
    (
        gives
            .iter()
            .map(|(v, b)| (v.to_string(), b.to_string()))
            .collect(),
        blocks.iter().map(|v| v.to_string()).collect(),
    )
}
fn site_json(state: &BashSite) -> (Value, Value) {
    (
        Value::Object(
            state
                .0
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        ),
        Value::Array(state.1.iter().map(|v| Value::String(v.clone())).collect()),
    )
}

/// A script graph: concrete loads (source, target, line state), and per
/// script its `source "$VAR/s.sh"` lines (var, line state, optional
/// script-dir guess).
#[derive(Default)]
struct Graph {
    loads: Vec<(String, String, BashSite)>,
    var_lines: BTreeMap<String, Vec<(String, BashSite, Option<String>)>>,
}

type Bindings = (
    BTreeMap<(String, usize), String>,
    HashSet<(String, String, String)>,
);

fn run(graph: &Graph, tree: &Tree, incoming_for: BashIncomingFn) -> Bindings {
    let entries: BTreeMap<String, Vec<Value>> = graph
        .var_lines
        .iter()
        .map(|(source, lines)| {
            let values = lines
                .iter()
                .enumerate()
                .map(|(i, (var, state, _))| {
                    let (bases, blocked) = site_json(state);
                    json!({
                        "var_name": var,
                        "suffix": "s.sh",
                        "dirname": false,
                        "var_bases": bases,
                        "blocked_vars": blocked,
                        "source_location": format!("V{i}"),
                    })
                })
                .collect();
            (source.clone(), values)
        })
        .collect();
    let var_sources: BTreeMap<String, Vec<&Value>> = entries
        .iter()
        .map(|(k, v)| (k.clone(), v.iter().collect()))
        .collect();
    let fallback_for_entry: BTreeMap<(String, usize), String> = graph
        .var_lines
        .iter()
        .flat_map(|(source, lines)| {
            lines.iter().enumerate().filter_map(move |(i, (_, _, fb))| {
                fb.as_ref().map(|fb| ((source.clone(), i), fb.clone()))
            })
        })
        .collect();
    let concrete: Vec<(String, String, String, BashSite)> = graph
        .loads
        .iter()
        .enumerate()
        .map(|(i, (s, t, state))| (s.clone(), t.clone(), format!("L{i}"), state.clone()))
        .collect();
    propagate_bash_var_sources_with(
        &var_sources,
        &concrete,
        &fallback_for_entry,
        std::slice::from_ref(&tree.root),
        &tree.root,
        &tree.ids,
        &BashLoaded::default(),
        incoming_for,
    )
}

fn random_site(rng: &mut Lcg, tree: &Tree, count: usize) -> BashSite {
    let mut state: BashSite = Default::default();
    for var in VARS {
        match rng.below(10) {
            0..=4 => {}
            5..=7 => {
                let base = if rng.below(6) == 0 {
                    OUTSIDE.to_string()
                } else {
                    tree.base(rng.below(count))
                };
                state.0.insert(var.to_string(), base);
            }
            _ => {
                state.1.insert(var.to_string());
            }
        }
    }
    state
}

fn random_graph(rng: &mut Lcg, tree: &Tree, count: usize) -> Graph {
    let n = 2 + rng.below(count - 1);
    let script = |k: usize| format!("s{k}");
    let mut graph = Graph::default();
    for _ in 0..rng.below(2 * n + 1) {
        let (s, t) = (rng.below(n), rng.below(n));
        let state = random_site(rng, tree, n);
        graph.loads.push((script(s), script(t), state));
    }
    for k in 0..n {
        for _ in 0..rng.below(3) {
            let var = VARS[rng.below(VARS.len())].to_string();
            let state = random_site(rng, tree, n);
            let fallback = (rng.below(5) < 2).then(|| script(rng.below(n)));
            graph
                .var_lines
                .entry(script(k))
                .or_default()
                .push((var, state, fallback));
        }
    }
    graph
}

fn same(graph: &Graph, tree: &Tree, what: &str) -> Bindings {
    let old = run(graph, tree, bash_incoming_fixed_point);
    let new = run(graph, tree, bash_incoming);
    assert_eq!(old, new, "{what}: the work list binds differently");
    new
}

fn active_of<'a>(graph: &'a Graph) -> BashActive<'a> {
    let mut active: BashActive<'a> = BTreeMap::new();
    for (s, t, state) in &graph.loads {
        if s != t {
            active
                .entry(t.clone())
                .or_default()
                .push((s.clone(), state));
        }
    }
    active
}

#[test]
fn work_list_decides_every_set_as_the_fixed_point_did() {
    let tree = tree(10);
    let needed: BTreeSet<String> = VARS.iter().map(|v| v.to_string()).collect();
    let mut rng = Lcg(0x5eed_0001);
    let (mut ones, mut manys) = (0, 0);
    for case in 0..5000 {
        let graph = random_graph(&mut rng, &tree, 10);
        let active = active_of(&graph);
        let mut identity = |base: &str| (base != OUTSIDE).then(|| PathBuf::from(base));
        let old = decisions(&bash_incoming_fixed_point(&active, &needed, &mut identity));
        let new = decisions(&bash_incoming(&active, &needed, &mut identity));
        assert_eq!(old, new, "case {case}");
        ones += new
            .values()
            .filter(|d| matches!(d, Decision::One(Some(_))))
            .count();
        manys += new.values().filter(|d| **d == Decision::Many).count();
    }
    // The cases reach both outcomes, so the comparison is not vacuous.
    assert!(ones > 500 && manys > 500, "ones {ones}, manys {manys}");
}

#[test]
fn work_list_binds_generated_graphs_as_the_fixed_point_did() {
    let tree = tree(7);
    let mut rng = Lcg(0x5eed_0002);
    let (mut bound, mut dropped) = (0, 0);
    for case in 0..2000 {
        let graph = random_graph(&mut rng, &tree, 7);
        let (resolved, drop) = same(&graph, &tree, &format!("case {case}"));
        bound += resolved.len();
        dropped += drop.len();
    }
    assert!(
        bound > 100 && dropped > 10,
        "bound {bound}, dropped {dropped}"
    );
}

#[test]
fn work_list_binds_shaped_graphs_as_the_fixed_point_did() {
    let tree = tree(6);
    let d = |k| tree.base(k);
    let s = |k: usize| format!("s{k}");
    let line = |var: &str| (var.to_string(), site(&[], &[]), None);
    let mut cases: Vec<(&str, Graph, usize)> = vec![];

    // Chain: s0 gives ROOT=d5 and loads s1, s1 -> s2 -> s3 pass it on.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    for k in 1..3 {
        g.loads.push((s(k), s(k + 1), site(&[], &[])));
    }
    g.var_lines.insert(s(3), vec![line("ROOT")]);
    cases.push(("chain", g, 1));

    // Chain whose binding feeds a second round: s3's line binds to s5,
    // which then reads LIB from s3's line state.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads.push((s(1), s(3), site(&[], &[])));
    g.var_lines.insert(
        s(3),
        vec![("ROOT".into(), site(&[("LIB", d(2).as_str())], &[]), None)],
    );
    g.var_lines.insert(s(5), vec![line("LIB")]);
    cases.push(("chain over rounds", g, 2));

    // Diamond, both sides give the same folder: bound.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(4).as_str())], &[])));
    g.loads
        .push((s(0), s(2), site(&[("ROOT", d(4).as_str())], &[])));
    g.loads.push((s(1), s(3), site(&[], &[])));
    g.loads.push((s(2), s(3), site(&[], &[])));
    g.var_lines.insert(s(3), vec![line("ROOT")]);
    cases.push(("diamond", g, 1));

    // Conflicting folders: the sides give d4 and d5.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(4).as_str())], &[])));
    g.loads
        .push((s(0), s(2), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads.push((s(1), s(3), site(&[], &[])));
    g.loads.push((s(2), s(3), site(&[], &[])));
    g.var_lines.insert(s(3), vec![line("ROOT")]);
    cases.push(("conflicting folders", g, 0));

    // Cycle s1 <-> s2 entered from s0: both bind.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads.push((s(1), s(2), site(&[], &[])));
    g.loads.push((s(2), s(1), site(&[], &[])));
    g.var_lines.insert(s(1), vec![line("ROOT")]);
    g.var_lines.insert(s(2), vec![line("ROOT")]);
    cases.push(("cycle", g, 2));

    // Cycle with a second entry giving another folder: neither binds.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads
        .push((s(0), s(2), site(&[("ROOT", d(4).as_str())], &[])));
    g.loads.push((s(1), s(2), site(&[], &[])));
    g.loads.push((s(2), s(1), site(&[], &[])));
    g.var_lines.insert(s(1), vec![line("ROOT")]);
    g.var_lines.insert(s(2), vec![line("ROOT")]);
    cases.push(("conflicting cycle", g, 0));

    // A blocked variable on one path: blocked and a folder make two.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads.push((s(0), s(2), site(&[], &["ROOT"])));
    g.loads.push((s(1), s(3), site(&[], &[])));
    g.loads.push((s(2), s(3), site(&[], &[])));
    g.var_lines.insert(s(3), vec![line("ROOT")]);
    cases.push(("blocked variable", g, 0));

    // A block on the line itself stops the chain there.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.loads.push((s(1), s(2), site(&[], &["ROOT"])));
    g.var_lines.insert(s(2), vec![line("ROOT")]);
    cases.push(("blocked in the chain", g, 0));

    // A folder outside the scan root counts as unsafe (None).
    let mut g = Graph::default();
    g.loads.push((s(0), s(1), site(&[("ROOT", OUTSIDE)], &[])));
    g.var_lines.insert(s(1), vec![line("ROOT")]);
    cases.push(("unsafe folder", g, 0));

    // Callers that never name the variable: no folder reaches s2.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("LIB", d(4).as_str())], &[])));
    g.loads.push((s(1), s(2), site(&[], &[])));
    g.var_lines.insert(s(2), vec![line("ROOT")]);
    cases.push(("never named", g, 0));

    // A script-dir guess is superseded by the caller's folder.
    let mut g = Graph::default();
    g.loads
        .push((s(0), s(1), site(&[("ROOT", d(5).as_str())], &[])));
    g.var_lines
        .insert(s(1), vec![("ROOT".into(), site(&[], &[]), Some(s(4)))]);
    cases.push(("superseded guess", g, 1));

    for (what, graph, expect) in &cases {
        let (resolved, _) = same(graph, &tree, what);
        assert_eq!(resolved.len(), *expect, "{what}: {resolved:?}");
    }
}
