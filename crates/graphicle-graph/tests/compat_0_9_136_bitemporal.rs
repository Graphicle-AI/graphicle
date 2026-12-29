// Adapted from Graphify 0.9.133, Apache-2.0; see NOTICE.md.
//! Compatibility tests for the history of a graph (Graphify 0.9.136,
//! 3bd47f0a), ported from upstream tests/test_bitemporal.py, and tests of its
//! command line and of what it refuses.
use graphicle::bitemporal::{
    History, Ingest, IngestReport, Lookup, Neighborhood, Policy, Store, View, edge_key,
    export_sqlite, git_commit_time,
};
use graphicle::cli::Output;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

fn graph(nodes: &[Value], edges: &[Value]) -> Value {
    json!({"nodes": nodes, "links": edges, "directed": true, "multigraph": false})
}

fn node(id: &str) -> Value {
    json!({"id": id, "label": id, "file_type": "code",
           "source_file": "a.blood", "source_location": "L1"})
}

fn with(mut record: Value, key: &str, value: &str) -> Value {
    record[key] = value.into();
    record
}

fn edge(source: &str, target: &str) -> Value {
    json!({"source": source, "target": target, "relation": "calls",
           "confidence": "EXTRACTED", "weight": 1.0, "source_location": "L1"})
}

/// Midnight of a day in 2026.
fn day(month: u32, day: u32) -> String {
    format!("2026-{month:02}-{day:02}T00:00:00+00:00")
}

fn at<'a>(valid: &'a str, tx: &'a str) -> Ingest<'a> {
    Ingest {
        valid_time: Some(valid),
        tx_time: Some(tx),
        ..Default::default()
    }
}

/// Folds `graph` in, valid and recorded at `time`.
fn fold(history: &mut History, graph: &Value, time: &str) -> IngestReport {
    history.ingest(graph, &at(time, time)).unwrap()
}

fn versions<'h>(history: &'h History, kind: &str, key: &str) -> &'h Vec<Value> {
    history.as_map()[kind][key].as_array().unwrap()
}

/// `_current`: the believed version recorded last.
fn current<'h>(history: &'h History, kind: &str, key: &str) -> &'h Value {
    versions(history, kind, key)
        .iter()
        .filter(|version| version["tx_to"].is_null())
        .max_by_key(|version| version["tx_from"].as_str().unwrap_or("").to_owned())
        .unwrap()
}

fn ids(graph: &Value) -> BTreeSet<&str> {
    let nodes = graph["nodes"].as_array().unwrap();
    nodes.iter().map(|n| n["id"].as_str().unwrap()).collect()
}

fn at_commit(sha: &str) -> View<'_> {
    View {
        sha: Some(sha),
        ..Default::default()
    }
}

#[test]
fn first_ingest_adds_all_facts_open() {
    let mut h = History::new();
    let g = graph(&[node("a"), node("b")], &[edge("a", "b")]);
    let r = fold(&mut h, &g, &day(1, 1));
    assert_eq!((r.added, r.superseded, r.tombstoned), (3, 0, 0));
    let a = current(&h, "nodes", "a");
    assert!(a["valid_to"].is_null() && a["tx_to"].is_null());
}

#[test]
fn reingest_identical_is_idempotent() {
    let mut h = History::new();
    let g = graph(&[node("a"), node("b")], &[edge("a", "b")]);
    fold(&mut h, &g, &day(1, 1));
    let r = fold(&mut h, &g, &day(1, 2));
    assert_eq!((r.added, r.superseded, r.unchanged), (0, 0, 3));
    assert_eq!(versions(&h, "nodes", "a").len(), 1);
}

#[test]
fn a_line_move_is_not_a_change() {
    let mut h = History::new();
    fold(&mut h, &graph(&[node("a")], &[]), &day(1, 1));
    let moved = with(node("a"), "source_location", "L99");
    let r = fold(&mut h, &graph(&[moved], &[]), &day(1, 2));
    assert_eq!((r.unchanged, r.superseded), (1, 0));
    assert_eq!(versions(&h, "nodes", "a").len(), 1);
}

#[test]
fn a_disappeared_fact_is_tombstoned_not_deleted() {
    let mut h = History::new();
    let g = graph(&[node("a"), node("b")], &[edge("a", "b")]);
    fold(&mut h, &g, &day(1, 1));
    let r = fold(&mut h, &graph(&[node("a")], &[]), &day(1, 2));
    assert_eq!(r.tombstoned, 2);
    assert_eq!(current(&h, "nodes", "b")["valid_to"], day(1, 2));
}

/// An edge of one confidence, then of another, folded in under `policy` as a
/// part of a graph.
fn conflict(
    policy: Policy,
    (first, first_at): (&str, &Ingest),
    (second, second_at): (&str, &Ingest),
) -> (History, IngestReport) {
    let one = |confidence| graph(&[], &[with(edge("a", "b"), "confidence", confidence)]);
    let mut h = History::new();
    h.ingest(&one(first), first_at).unwrap();
    let how = Ingest {
        policy,
        partial: true,
        ..*second_at
    };
    let r = h.ingest(&one(second), &how).unwrap();
    (h, r)
}

fn confidence(history: &History) -> &Value {
    &current(history, "edges", &edge_key(&edge("a", "b")))["attrs"]["confidence"]
}

#[test]
fn a_different_valid_time_is_a_revision() {
    let (one, two) = (day(1, 1), day(1, 2));
    let (h, r) = conflict(
        Policy::TxLatest,
        ("EXTRACTED", &at(&one, &one)),
        ("INFERRED", &at(&two, &two)),
    );
    assert_eq!((r.revised, r.superseded), (1, 0));
    let all = versions(&h, "edges", &edge_key(&edge("a", "b")));
    assert_eq!(all.len(), 2);
    assert_eq!(all[0]["valid_to"], two);
    assert!(all[0]["tx_to"].is_null());
    assert_eq!(confidence(&h), "INFERRED");
}

#[test]
fn the_same_valid_time_is_a_correction() {
    let (one, later) = (day(1, 1), day(5, 1));
    let (h, r) = conflict(
        Policy::TxLatest,
        ("EXTRACTED", &at(&one, &one)),
        ("INFERRED", &at(&one, &later)),
    );
    assert_eq!((r.superseded, r.revised), (1, 0));
    let all = versions(&h, "edges", &edge_key(&edge("a", "b")));
    assert_eq!(all[0]["tx_to"], later);
    assert_eq!(confidence(&h), "INFERRED");
}

#[test]
fn the_confidence_policy_keeps_the_stronger_fact() {
    let (one, two) = (day(1, 1), day(1, 2));
    let (h, r) = conflict(
        Policy::Confidence,
        ("EXTRACTED", &at(&one, &one)),
        ("INFERRED", &at(&two, &two)),
    );
    assert_eq!((r.kept_existing, r.superseded), (1, 0));
    assert_eq!(confidence(&h), "EXTRACTED");
}

#[test]
fn the_confidence_policy_takes_a_stronger_fact() {
    let (one, two) = (day(1, 1), day(1, 2));
    let (h, r) = conflict(
        Policy::Confidence,
        ("INFERRED", &at(&one, &one)),
        ("EXTRACTED", &at(&two, &two)),
    );
    assert_eq!(r.revised, 1);
    assert_eq!(confidence(&h), "EXTRACTED");
}

#[test]
fn the_valid_latest_policy_rejects_an_older_snapshot() {
    let (june, second, third, january) = (day(6, 1), day(6, 2), day(6, 3), day(1, 1));
    let (_, r) = conflict(
        Policy::ValidLatest,
        ("EXTRACTED", &at(&june, &second)),
        ("INFERRED", &at(&january, &third)),
    );
    assert_eq!((r.kept_existing, r.superseded), (1, 0));
}

#[test]
fn a_reappearance_after_a_tombstone_opens_a_new_interval() {
    let mut h = History::new();
    let g = graph(&[node("foo")], &[]);
    fold(&mut h, &g, &day(1, 1));
    fold(&mut h, &graph(&[], &[]), &day(2, 1));
    let r = fold(&mut h, &g, &day(3, 1));
    assert_eq!((r.reappeared, r.unchanged, r.added), (1, 0, 0));
    assert_eq!(versions(&h, "nodes", "foo").len(), 2);
    let present = |time: &str| ids(&h.as_of(Some(time), Some(&day(6, 1)))).contains("foo");
    assert!(present(&day(1, 15)));
    assert!(!present(&day(2, 15)));
    assert!(present(&day(3, 15)));
}

#[test]
fn a_changed_reappearance_does_not_extend_over_the_gap() {
    let mut h = History::new();
    let x = |label| graph(&[with(node("x"), "label", label)], &[]);
    fold(&mut h, &x("A"), &day(1, 1));
    fold(&mut h, &graph(&[], &[]), &day(2, 1));
    fold(&mut h, &x("B"), &day(3, 1));
    let label = |time: &str| h.as_of(Some(time), Some(&day(6, 1)))["nodes"][0]["label"].clone();
    assert_eq!(label(&day(1, 15)), "A");
    assert_eq!(label(&day(2, 15)), Value::Null);
    assert_eq!(label(&day(3, 15)), "B");
}

#[test]
fn as_of_tells_the_current_view_from_a_past_one() {
    let mut h = History::new();
    fold(&mut h, &graph(&[node("a"), node("b")], &[]), &day(1, 1));
    fold(&mut h, &graph(&[node("a")], &[]), &day(1, 2));
    let june = day(6, 1);
    let now = h.as_of(Some(&june), Some(&june));
    assert_eq!(ids(&now), BTreeSet::from(["a"]));
    let past = h.as_of(Some("2026-01-01T12:00:00+00:00"), Some(&june));
    assert_eq!(ids(&past), BTreeSet::from(["a", "b"]));
}

#[test]
fn as_of_a_past_transaction_time_shows_the_old_belief() {
    let (one, later) = (day(1, 1), day(5, 1));
    let (h, _) = conflict(
        Policy::TxLatest,
        ("EXTRACTED", &at(&one, &one)),
        ("INFERRED", &at(&one, &later)),
    );
    let june = day(6, 1);
    let known = |tx: &str| h.as_of(Some(&june), Some(tx))["links"][0]["confidence"].clone();
    assert_eq!(known(&day(2, 1)), "EXTRACTED");
    assert_eq!(known(&june), "INFERRED");
}

/// Folds graphs of these nodes in, each for its commit.
fn commits(steps: &[(&str, &str, &[&str])]) -> History {
    let mut h = History::new();
    for (i, (sha, valid, names)) in steps.iter().enumerate() {
        let nodes: Vec<Value> = names.iter().map(|name| node(name)).collect();
        let tx = format!("t{i}");
        let how = Ingest {
            commit: Some(sha),
            ..at(valid, &tx)
        };
        h.ingest(&graph(&nodes, &[]), &how).unwrap();
    }
    h
}

#[test]
fn at_commit_reconstructs_each_commit() {
    let h = commits(&[
        ("sha0", &day(1, 1), &["a", "b"]),
        ("sha1", &day(2, 1), &["a", "b", "c"]),
        ("sha2", &day(3, 1), &["a", "c"]),
    ]);
    for (sha, expected) in [("sha0", "a b"), ("sha1", "a b c"), ("sha2", "a c")] {
        let expected: BTreeSet<&str> = expected.split(' ').collect();
        assert_eq!(ids(&h.at_commit(sha).unwrap()), expected, "{sha}");
    }
}

#[test]
fn at_commit_does_not_depend_on_dates() {
    let same = day(1, 1);
    let h = commits(&[("sha0", &same, &["a"]), ("sha1", &same, &["a", "b"])]);
    assert_eq!(ids(&h.at_commit("sha0").unwrap()), BTreeSet::from(["a"]));
    assert_eq!(
        ids(&h.at_commit("sha1").unwrap()),
        BTreeSet::from(["a", "b"])
    );
}

#[test]
fn a_commit_is_found_by_the_start_of_its_name() {
    let h = commits(&[
        ("abcdef1234567890", &day(1, 1), &["a"]),
        ("abcdff1234567890", &day(1, 2), &["b"]),
    ]);
    assert_eq!(ids(&h.at_commit("abcdef").unwrap()), BTreeSet::from(["a"]));
    // Three characters are too few to be looked for.
    for sha in ["deadbeef", "abc", ""] {
        let missing = h.at_commit(sha).unwrap_err();
        assert!(matches!(missing, Lookup::Missing(_)), "{sha}: {missing}");
    }
    let several = h.at_commit("abcd").unwrap_err();
    assert!(matches!(several, Lookup::Ambiguous(..)));
    assert_eq!(
        several.to_string(),
        "ambiguous commit 'abcd': matches abcdef123456, abcdff123456"
    );
}

#[test]
fn at_commit_shows_a_reappearance() {
    let h = commits(&[
        ("s0", &day(1, 1), &["x"]),
        ("s1", &day(2, 1), &[]),
        ("s2", &day(3, 1), &["x"]),
    ]);
    let present = |sha| ids(&h.at_commit(sha).unwrap()).contains("x");
    assert!(present("s0") && !present("s1") && present("s2"));
}

#[test]
fn the_timeline_reports_versions() {
    let mut h = History::new();
    let a = with(node("a"), "label", "alpha");
    fold(&mut h, &graph(&[a], &[]), &day(1, 1));
    fold(&mut h, &graph(&[], &[]), &day(2, 1));
    let rows = h.timeline("a");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].valid_to, Some(day(2, 1)));
    assert!(rows[0].open);
    assert_eq!(h.timeline("alpha"), rows);
}

#[test]
fn stats_count_the_live_and_the_tombstoned() {
    let mut h = History::new();
    let g = graph(&[node("a"), node("b")], &[edge("a", "b")]);
    fold(&mut h, &g, &day(1, 1));
    fold(&mut h, &graph(&[node("a")], &[]), &day(2, 1));
    let s = h.stats();
    assert_eq!((s.node_entities, s.node_live, s.node_tombstoned), (2, 1, 1));
    assert_eq!(s.edge_tombstoned, 1);
}

#[test]
fn a_history_is_the_same_after_a_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.json");
    let mut h = History::new();
    fold(&mut h, &graph(&[node("a")], &[]), &day(1, 1));
    h.save(&path).unwrap();
    assert_eq!(History::load(&path).unwrap(), h);
    // Upstream's form, to the byte.
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        concat!(
            r#"{"schema":"bitemporal-1","nodes":{"a":[{"#,
            r#""valid_from":"2026-01-01T00:00:00+00:00","valid_to":null,"#,
            r#""tx_from":"2026-01-01T00:00:00+00:00","tx_to":null,"#,
            r#""attrs":{"id":"a","label":"a","file_type":"code","#,
            r#""source_file":"a.blood","source_location":"L1"}}]},"#,
            r#""edges":{},"commits":[]}"#
        )
    );
}

#[test]
fn a_file_that_is_no_history_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.json");
    for bad in [
        json!({"nodes": [], "links": []}),
        json!([]),
        json!({"nodes": {"a": [{}]}, "edges": {}}),
        json!({"nodes": {"a": [{"attrs": {}, "tx_to": 1}]}, "edges": {}}),
        json!({"nodes": {}, "edges": {}, "commits": [{"seq": "0", "sha": "a"}]}),
    ] {
        fs::write(&path, bad.to_string()).unwrap();
        let error = History::load(&path).unwrap_err().to_string();
        assert!(
            error.ends_with("bad.json is not a bitemporal history file"),
            "{bad}: {error}"
        );
    }
    assert_eq!(
        History::load(&dir.path().join("none.json")).unwrap(),
        History::new()
    );
}

/// A graph that is not one changes nothing.
#[test]
fn a_bad_graph_leaves_the_history_as_it_was() {
    let mut h = History::new();
    fold(&mut h, &graph(&[node("a")], &[]), &day(1, 1));
    let before = h.clone();
    for bad in [
        json!([]),
        json!({"nodes": "x"}),
        json!({"nodes": [node("b"), 1]}),
        json!({"nodes": [node("b")], "links": [1]}),
    ] {
        assert!(h.ingest(&bad, &at("x", "x")).is_err(), "{bad}");
        assert_eq!(h, before, "{bad}");
    }
}

// Source citations.

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Commits `files` in a new repository and gives the commit's name.
fn repository(folder: &Path, files: &[(&str, &str)]) -> String {
    git(folder, &["init", "-q"]);
    for (name, text) in files {
        let path = folder.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    git(folder, &["add", "-A", "-f"]);
    git(folder, &["commit", "-q", "-m", "c0"]);
    git(folder, &["rev-parse", "HEAD"])
}

fn located(id: &str, file: &str, location: &str) -> Value {
    json!({"id": id, "label": id, "file_type": "code",
           "source_file": file, "source_location": location})
}

fn recorded(nodes: &[Value], shas: &[&str]) -> History {
    let mut h = History::new();
    for (i, sha) in shas.iter().enumerate() {
        let time = day(1, u32::try_from(i).unwrap() + 1);
        let how = Ingest {
            commit: Some(sha),
            ..at(&time, &time)
        };
        h.ingest(&graph(nodes, &[]), &how).unwrap();
    }
    h
}

/// The lines cited for `selector`, or the reason there are none.
fn cited(h: &History, selector: &str, repo: &Path, view: &View) -> Result<Vec<String>, String> {
    let rows = h.cite(selector, repo, view, 0).unwrap();
    assert_eq!(rows.len(), 1, "{selector}");
    match &rows[0].text {
        Some(lines) => Ok(lines.iter().map(|line| line.line.clone()).collect()),
        None => Err(rows[0].reason.unwrap().to_owned()),
    }
}

#[test]
fn a_citation_has_the_text_of_its_commit() {
    let dir = tempfile::tempdir().unwrap();
    let text = |v: u32| format!("import x\nclass Foo:  # v{v}\n    pass\n");
    let first = repository(dir.path(), &[("m.py", &text(1))]);
    fs::write(dir.path().join("m.py"), text(2)).unwrap();
    git(dir.path(), &["commit", "-qam", "c1"]);
    let second = git(dir.path(), &["rev-parse", "HEAD"]);
    fs::write(dir.path().join("m.py"), text(3)).unwrap();

    let h = recorded(&[located("Foo", "m.py", "L2")], &[&first, &second]);
    for (view, source, line) in [
        (View::default(), "worktree", "class Foo:  # v3"),
        (at_commit(&first), &first[..12], "class Foo:  # v1"),
        (at_commit(&second), &second[..12], "class Foo:  # v2"),
    ] {
        let rows = h.cite("Foo", dir.path(), &view, 0).unwrap();
        assert_eq!(rows[0].source.as_deref(), Some(source));
        assert_eq!(rows[0].text.as_ref().unwrap()[0].line, line);
    }
}

#[test]
fn a_citation_has_the_lines_around() {
    let dir = tempfile::tempdir().unwrap();
    let sha = repository(dir.path(), &[("m.py", "a\nb\nTARGET\nd\ne\n")]);
    let h = recorded(&[located("T", "m.py", "L3")], &[&sha]);
    for view in [View::default(), at_commit(&sha)] {
        let rows = h.cite("T", dir.path(), &view, 1).unwrap();
        let lines = rows[0].text.as_ref().unwrap();
        let lines: Vec<(i64, &str)> = lines.iter().map(|l| (l.n, l.line.as_str())).collect();
        assert_eq!(lines, [(2, "b"), (3, "TARGET"), (4, "d")]);
        // As many as there are.
        let all = h.cite("T", dir.path(), &view, i64::MAX).unwrap();
        assert_eq!(all[0].text.as_ref().unwrap().len(), 5);
    }
}

#[test]
fn a_citation_that_misses_says_why() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("short.py"), "a\n").unwrap();
    let nodes = [
        json!({"id": "n", "label": "n", "file_type": "code"}),
        located("g", "absent.py", "L5"),
        located("s", "short.py", "L5"),
    ];
    let mut h = History::new();
    fold(&mut h, &graph(&nodes, &[]), &day(1, 1));
    let why = |id: &str| cited(&h, id, dir.path(), &View::default()).unwrap_err();
    assert_eq!(why("n"), "no source location recorded");
    assert_eq!(why("g"), "file not found in work tree");
    assert_eq!(why("s"), "line past end of file at that commit");
    fold(&mut h, &graph(&[], &[]), &day(1, 2));
    let gone = cited(&h, "g", dir.path(), &View::default());
    assert_eq!(gone.unwrap_err(), "not present in this view");
}

/// The file names and the commit's name come from a file that a repository
/// can ship.
#[test]
fn a_citation_reads_nothing_outside_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("r");
    fs::create_dir(&repo).unwrap();
    fs::write(dir.path().join("outside.py"), "outside\n").unwrap();
    let absolute = dir.path().join("outside.py").display().to_string();
    let key = "api_key = \"sk-proj-abcdefghijklmnopqrstuvwxyz0123456789ABCD\"\n";
    let sha = repository(
        &repo,
        &[
            (".env", "SECRET=1\n"),
            ("in/m.py", "inside\n"),
            ("k.py", key),
        ],
    );
    let nodes = [
        located("up", "../outside.py", "L1"),
        located("abs", &absolute, "L1"),
        located("share", "//nas/x/outside.py", "L1"),
        located("env", ".env", "L1"),
        located("in", "in/m.py", "L1"),
        located("key", "k.py", "L1"),
    ];
    let h = recorded(&nodes, &[&sha]);
    for view in [View::default(), at_commit(&sha)] {
        for id in ["up", "abs", "share", "env"] {
            let text = cited(&h, id, &repo, &view);
            assert!(text.is_err(), "{id} in {view:?}: {text:?}");
        }
        assert_eq!(cited(&h, "in", &repo, &view).unwrap(), ["inside"]);
        let masked = cited(&h, "key", &repo, &view).unwrap();
        assert!(!masked[0].contains("abcdefghijklmnop"), "{masked:?}");
    }
    // Relative to the folder asked about, as in the work tree.
    let inner = recorded(&[located("m", "m.py", "L1")], &[&sha]);
    let text = cited(&inner, "m", &repo.join("in"), &at_commit(&sha));
    assert_eq!(text.unwrap(), ["inside"]);
    // A name git would read as an option or an expression is not given to it.
    let wrote = dir.path().join("wrote");
    for name in [
        format!("--output={}", wrote.display()),
        "HEAD..HEAD".to_owned(),
        "HEAD^{tree}".to_owned(),
        "HEAD@{0}".to_owned(),
    ] {
        let h = recorded(&[located("in", "in/m.py", "L1")], &[&name]);
        let why = cited(&h, "in", &repo, &at_commit(&name)).unwrap_err();
        assert_eq!(why, "the recorded commit name is not one of git's");
    }
    assert!(!wrote.exists());
}

#[cfg(unix)]
#[test]
fn a_citation_does_not_follow_a_link_out_of_the_repository() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("r");
    fs::create_dir(&repo).unwrap();
    fs::write(dir.path().join("outside.py"), "outside\n").unwrap();
    std::os::unix::fs::symlink("../outside.py", repo.join("link.py")).unwrap();
    let h = recorded(&[located("l", "link.py", "L1")], &["sha0"]);
    let why = cited(&h, "l", &repo, &View::default()).unwrap_err();
    assert_eq!(why, "file not found in work tree");
}

#[test]
fn the_commit_time_is_in_utc() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(git_commit_time(dir.path()), None);
    repository(dir.path(), &[("m.py", "a\n")]);
    let time = git_commit_time(dir.path()).unwrap();
    assert!(time.ends_with("+00:00"), "{time}");
    assert_eq!(git_commit_time(&dir.path().join("m.py")), Some(time));
}

// The SQLite store.

/// c0 {a, b | a -> b}; c1 adds c and b -> c; c2 drops b and has a -> c.
fn three_commits() -> History {
    let mut h = History::new();
    for (sha, month, nodes, edges) in [
        ("sha0aaa", 1, &["a", "b"][..], &[("a", "b")][..]),
        ("sha1bbb", 2, &["a", "b", "c"], &[("a", "b"), ("b", "c")]),
        ("sha2ccc", 3, &["a", "c"], &[("a", "c")]),
    ] {
        let nodes: Vec<Value> = nodes.iter().map(|id| node(id)).collect();
        let edges: Vec<Value> = edges.iter().map(|(s, t)| edge(s, t)).collect();
        let time = day(month, 1);
        let how = Ingest {
            commit: Some(sha),
            ..at(&time, &time)
        };
        h.ingest(&graph(&nodes, &edges), &how).unwrap();
    }
    h
}

fn sorted(records: &[Value]) -> Vec<String> {
    let mut records: Vec<String> = records.iter().map(Value::to_string).collect();
    records.sort();
    records
}

/// A graph without the order of its records.
fn norm(graph: &Value) -> (Vec<String>, Vec<String>) {
    let of = |key: &str| sorted(graph[key].as_array().unwrap());
    (of("nodes"), of("links"))
}

fn norm_near(near: &Neighborhood) -> (Option<Value>, Vec<String>, Vec<String>) {
    (
        near.node.clone(),
        sorted(&near.edges),
        sorted(&near.neighbors),
    )
}

#[test]
fn the_store_gives_the_graphs_the_history_gives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.db");
    let h = three_commits();
    let written = export_sqlite(&h, &path).unwrap();
    assert_eq!(written.commits, 3);
    assert!(written.versions > 0);
    let store = Store::open(&path).unwrap();
    for sha in ["sha0aaa", "sha1bbb", "sha2ccc", "sha1"] {
        assert_eq!(
            norm(&store.at_commit(sha).unwrap()),
            norm(&h.at_commit(sha).unwrap()),
            "{sha}"
        );
    }
    for valid in [day(1, 15), day(2, 15), day(3, 15)] {
        assert_eq!(
            norm(&store.as_of(Some(&valid), None).unwrap()),
            norm(&h.as_of(Some(&valid), None)),
            "{valid}"
        );
    }
    // `%` is no wildcard, as in history.json.
    for sha in ["nope999", "sha", "sha%"] {
        for missing in [store.at_commit(sha), h.at_commit(sha)] {
            assert!(matches!(missing, Err(Lookup::Missing(_))), "{sha}");
        }
    }
    // A prefix is found in any case in the store only, as upstream's `LIKE`.
    assert_eq!(
        norm(&store.at_commit("SHA1b").unwrap()),
        norm(&h.at_commit("sha1b").unwrap())
    );
    assert!(matches!(h.at_commit("SHA1b"), Err(Lookup::Missing(_))));
}

#[test]
fn neighbors_are_those_of_the_view() {
    let h = three_commits();
    let near = h.neighbors("b", &at_commit("sha1bbb")).unwrap();
    assert_eq!(near.node.unwrap()["id"], "b");
    let ends: Vec<(&Value, &Value)> = near
        .edges
        .iter()
        .map(|e| (&e["source"], &e["target"]))
        .collect();
    assert_eq!(
        ends,
        [(&json!("a"), &json!("b")), (&json!("b"), &json!("c"))]
    );
    let ids: Vec<&Value> = near.neighbors.iter().map(|n| &n["id"]).collect();
    assert_eq!(ids, ["a", "c"]);
    let gone = h.neighbors("b", &at_commit("sha2ccc")).unwrap();
    assert_eq!(gone, Neighborhood::default());
}

#[test]
fn the_store_gives_the_neighbors_the_history_gives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("h.db");
    let h = three_commits();
    export_sqlite(&h, &path).unwrap();
    let store = Store::open(&path).unwrap();
    let valid = day(2, 15);
    let instant = View {
        valid_at: Some(&valid),
        ..Default::default()
    };
    let views = [
        at_commit("sha0aaa"),
        at_commit("sha1bbb"),
        at_commit("sha2ccc"),
        View::default(),
        instant,
    ];
    for view in &views {
        for id in ["a", "b", "c", "none"] {
            assert_eq!(
                norm_near(&store.neighbors(id, view).unwrap()),
                norm_near(&h.neighbors(id, view).unwrap()),
                "{id} in {view:?}"
            );
        }
    }
}

#[test]
fn an_export_replaces_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new/h.db");
    export_sqlite(&three_commits(), &path).unwrap();
    let first = fs::metadata(&path).unwrap().len();
    let small = recorded(&[node("a")], &["only"]);
    export_sqlite(&small, &path).unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(
        norm(&store.at_commit("only").unwrap()),
        norm(&small.at_commit("only").unwrap())
    );
    assert!(fs::metadata(&path).unwrap().len() <= first);
    // Nothing else is left beside it.
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn a_missing_store_is_not_made() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("none.db");
    assert!(Store::open(&path).is_err());
    assert!(!path.exists());
    fs::write(&path, "not a database, but long enough to look like one").unwrap();
    let opened = Store::open(&path).and_then(|store| store.as_of(None, None));
    assert!(opened.is_err());
}

// The command line.

fn cli(args: &[&str]) -> Output {
    graphicle::cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_str().unwrap().to_owned()
    }

    /// `history` with this project's history file.
    fn history(&self, args: &[&str]) -> Output {
        let file = self.path("history.json");
        cli(&[&["history"], args, &["--history", &file]].concat())
    }

    fn ingest(&self, graph: &Value, args: &[&str]) -> Output {
        let file = self.path("graph.json");
        fs::write(&file, graph.to_string()).unwrap();
        self.history(&[&["ingest", &file], args].concat())
    }
}

#[track_caller]
fn printed(out: &Output) -> &str {
    assert_eq!(out.exit_code, 0, "{}{}", out.stdout, out.stderr);
    &out.stdout
}

#[test]
fn the_commands_answer_from_what_was_ingested() {
    let p = Project::new();
    let g = graph(&[node("a"), node("b")], &[edge("a", "b")]);
    let out = p.ingest(&g, &["--valid", "2026-01-01", "--commit", "sha0aaa"]);
    let graph_path = p.path("graph.json");
    assert_eq!(
        printed(&out),
        format!(
            "ingested {graph_path} with policy=tx-latest (valid_time=2026-01-01, commit=sha0aaa):\n  \
             +3 new, 0 reappeared, 0 revised, 0 corrected, 0 kept, 0 tombstoned, 0 unchanged\n"
        )
    );
    let out = p.ingest(
        &graph(&[node("a")], &[]),
        &[
            "--valid=2026-02-01",
            "--commit=sha1bbb",
            "--tx",
            "2026-02-02",
        ],
    );
    assert!(printed(&out).contains(" 2 tombstoned, 1 unchanged\n"));

    let out = p.history(&["stats"]);
    assert_eq!(
        printed(&out),
        format!(
            "history: {}  (schema bitemporal-1)\n  \
             nodes: 2 entities, 2 versions, 1 live, 1 tombstoned\n  \
             edges: 1 entities, 1 versions, 0 live, 1 tombstoned\n  \
             commits recorded: 2\n",
            p.path("history.json")
        )
    );
    let out = p.history(&["timeline", "b"]);
    let text = printed(&out);
    assert!(
        text.starts_with("[edge] a -> b -> calls (calls)\n    valid: 2026-01-01 -> 2026-02-01\n")
    );
    assert!(text.contains("[node] b (node)\n"), "{text}");
    assert!(text.contains(" -> current\n"), "{text}");
    let out = p.history(&["timeline", "zzz"]);
    assert_eq!(printed(&out), "no history for 'zzz'\n");

    let out = p.history(&["at-commit", "sha0"]);
    let shown: Value = serde_json::from_str(printed(&out)).unwrap();
    assert_eq!(ids(&shown), BTreeSet::from(["a", "b"]));
    assert!(out.stdout.starts_with(r#"{"nodes": [{"id": "a", "#));
    let file = p.path("then.json");
    let out = p.history(&["as-of", "2026-01-15", "--out", &file]);
    assert_eq!(
        printed(&out),
        format!("wrote 2 nodes, 1 edges to {file} (valid_at=2026-01-15, tx_at=now)\n")
    );
    let shown: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(ids(&shown), BTreeSet::from(["a", "b"]));

    let store = p.path("h.db");
    let out = p.history(&["export-sqlite", &store]);
    assert_eq!(
        printed(&out),
        format!("wrote 3 versions, 2 commits to {store}\n")
    );
    for source in [&["--store", store.as_str()][..], &[]] {
        let near = [&["neighbors", "a", "--at-commit", "sha0aaa"], source].concat();
        assert_eq!(
            printed(&p.history(&near)),
            "a  (1 edges, 1 neighbours)\n  [calls] a -> b\n"
        );
        let gone = [&["neighbors", "b"], source].concat();
        assert_eq!(
            printed(&p.history(&gone)),
            "no neighbourhood for 'b' in this view\n"
        );
        let then = [&["at-commit", "sha1bbb"], source].concat();
        let shown: Value = serde_json::from_str(printed(&p.history(&then))).unwrap();
        assert_eq!(ids(&shown), BTreeSet::from(["a"]));
    }
}

#[test]
fn cite_prints_the_lines() {
    let p = Project::new();
    fs::write(p.path("m.py"), "x\nTARGET\n").unwrap();
    let nodes = [located("T", "m.py", "L2"), located("U", "none.py", "L2")];
    let ingested = p.ingest(&graph(&nodes, &[]), &["--commit", ""]);
    assert!(printed(&ingested).contains("commit=-)"));
    let repo = p.path("");
    let out = p.history(&["cite", "T", "--repo", &repo, "--context", "1"]);
    assert_eq!(
        printed(&out),
        "[node] T  m.py:2 @ worktree\n      1  x\n      2  TARGET\n"
    );
    let out = p.history(&["cite", "U", "--repo", &repo]);
    assert_eq!(
        printed(&out),
        "[node] U  none.py:2 @ worktree\n  -- file not found in work tree\n"
    );
}

#[test]
fn a_policy_and_a_partial_graph_are_taken() {
    let p = Project::new();
    let strong = graph(&[], &[edge("a", "b"), edge("b", "c")]);
    let weak = graph(&[], &[with(edge("a", "b"), "confidence", "INFERRED")]);
    printed(&p.ingest(&strong, &["--valid", "2026-01-01"]));
    let args = [
        "--partial",
        "--policy",
        "confidence",
        "--valid",
        "2026-01-02",
    ];
    let out = p.ingest(&weak, &args);
    assert!(printed(&out).contains(" 1 kept, 0 tombstoned, 0 unchanged\n"));
}

/// Upstream's exit codes: 2 for a command line, 4 for a commit or a history
/// that does not answer, 1 for the rest.
#[test]
fn errors_have_their_exit_codes() {
    let p = Project::new();
    printed(&p.ingest(&graph(&[node("a")], &[]), &["--commit", "sha0aaa"]));
    for (args, code, message) in [
        (
            &["nonsense"][..],
            2,
            "error: unknown history subcommand 'nonsense'\nUsage:\n",
        ),
        (
            &["timeline"],
            2,
            "Usage: graphicle-graph history timeline <selector>",
        ),
        (
            &["at-commit", "--out", "x"],
            2,
            "Usage: graphicle-graph history at-commit",
        ),
        (
            &["ingest", "x", "--policy", "best"],
            2,
            "error: --policy must be one of tx-latest, confidence, valid-latest\n",
        ),
        (
            &["cite", "a", "--context", "x"],
            2,
            "error: --context must be an integer\n",
        ),
        (
            &["at-commit", "none"],
            4,
            "error: \"no ingested commit matches 'none'\"\n",
        ),
        (
            &["cite", "a", "--at-commit", "none"],
            4,
            "error: \"no ingested commit",
        ),
        (
            &["neighbors", "a", "--at-commit", "none"],
            4,
            "error: \"no ingested commit",
        ),
        (
            &["ingest", "/no/such.json"],
            1,
            "error: not found: /no/such.json\n",
        ),
        (
            &["as-of", "2026", "--store", "/no/such.db"],
            1,
            "error: history store not found",
        ),
    ] {
        let out = p.history(args);
        assert_eq!(
            out.exit_code, code,
            "{args:?}: {}{}",
            out.stdout, out.stderr
        );
        assert!(out.stderr.starts_with(message), "{args:?}: {}", out.stderr);
        assert_eq!(out.stdout, "", "{args:?}");
    }
    let bare = cli(&["history"]);
    assert_eq!(bare.exit_code, 2);
    let value = cli(&["history", "stats", "--history"]);
    assert_eq!(value.stderr, "error: --history requires a value\n");
    assert_eq!(value.exit_code, 2);
    let help = cli(&["history", "--help"]);
    assert_eq!(printed(&help), bare.stderr);

    fs::write(p.path("history.json"), "[]").unwrap();
    for (args, code) in [(&["at-commit", "sha0"][..], 4), (&["stats"], 1)] {
        let out = p.history(args);
        assert_eq!(out.exit_code, code, "{args:?}");
        assert!(out.stderr.ends_with("is not a bitemporal history file\n"));
    }
}

#[test]
fn an_update_folds_its_graph_into_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap();
    let first = repository(
        dir.path(),
        &[("m.py", "def a():\n    pass\n\ndef b():\n    a()\n")],
    );
    let update = || {
        let out = cli(&["update", root, "--history"]);
        let text = printed(&out).to_owned();
        let folded = text.find("History updated (").unwrap();
        assert!(folded < text.find("Code graph updated.").unwrap(), "{text}");
        text
    };
    update();
    fs::write(dir.path().join("m.py"), "def a():\n    pass\n").unwrap();
    git(dir.path(), &["commit", "-qam", "c1"]);
    let second = git(dir.path(), &["rev-parse", "HEAD"]);
    update();

    let h = History::load(&dir.path().join(".graphicle/history.json")).unwrap();
    assert_eq!(h.stats().commits, 2);
    let labels = |sha: &str| -> BTreeSet<String> {
        let then = h.at_commit(sha).unwrap();
        let nodes = then["nodes"].as_array().unwrap().iter();
        nodes
            .map(|n| n["label"].as_str().unwrap().to_owned())
            .collect()
    };
    assert!(labels(&first).contains("b()"));
    assert!(labels(&second).contains("a()") && !labels(&second).contains("b()"));
    // The second graph is the one the update wrote.
    let raw = fs::read_to_string(dir.path().join(".graphicle/graph.json")).unwrap();
    let written: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(ids(&h.at_commit(&second).unwrap()), ids(&written));
    // Without the option nothing is recorded.
    printed(&cli(&["update", root]));
    let after = History::load(&dir.path().join(".graphicle/history.json")).unwrap();
    assert_eq!(after, h);
}

/// A history that cannot be used does not fail the update, and a link in the
/// output folder is replaced rather than written through.
#[test]
fn an_update_survives_a_bad_history() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("r");
    fs::create_dir_all(root.join(".graphicle")).unwrap();
    fs::write(root.join("m.py"), "def a():\n    pass\n").unwrap();
    let history = root.join(".graphicle/history.json");
    fs::write(&history, "{}").unwrap();
    let out = cli(&["update", root.to_str().unwrap(), "--history"]);
    assert!(printed(&out).contains("Code graph updated."));
    assert!(
        out.stderr.contains("[graphicle history] skipped: "),
        "{}",
        out.stderr
    );
    assert_eq!(fs::read_to_string(&history).unwrap(), "{}");

    #[cfg(unix)]
    {
        let elsewhere = dir.path().join("elsewhere.json");
        let mut old = History::new();
        fold(&mut old, &graph(&[node("old")], &[]), &day(1, 1));
        old.save(&elsewhere).unwrap();
        let before = fs::read(&elsewhere).unwrap();
        fs::rename(&history, dir.path().join("bad.json")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &history).unwrap();
        let out = cli(&["update", root.to_str().unwrap(), "--history"]);
        assert!(
            printed(&out).contains("History updated ("),
            "{}",
            out.stderr
        );
        assert_eq!(fs::read(&elsewhere).unwrap(), before);
        assert!(fs::symlink_metadata(&history).unwrap().is_file());
    }
}
