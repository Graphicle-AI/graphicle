//! TEMPORARY diagnostic (remove before the release): prints how the graph an
//! incremental update writes differs from the next full update's.
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

fn update(root: &Path, out: &Path, home: &Path) -> String {
    let run = Command::new(env!("CARGO_BIN_EXE_graphicle-graph"))
        .args(["update", root.to_str().unwrap()])
        .current_dir(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("GRAPHICLE_OUT", out)
        .env("GRAPHICLE_MTIME_GRANULARITY_MS", "0")
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
    String::from_utf8_lossy(&run.stdout).into_owned()
}

fn rows(out: &Path) -> (BTreeSet<String>, String) {
    let text = std::fs::read_to_string(out.join("graph.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let mut set = BTreeSet::new();
    for n in v["nodes"].as_array().unwrap() {
        set.insert(format!("N {n}"));
    }
    for e in v
        .get("links")
        .or_else(|| v.get("edges"))
        .and_then(|l| l.as_array())
        .unwrap()
    {
        set.insert(format!("E {e}"));
    }
    let mut graph = v["graph"].clone();
    if let Some(m) = graph.as_object_mut() {
        m.remove("built_at_commit");
    }
    (set, graph.to_string())
}

#[test]
fn zz_diag_incremental_against_full() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (root, out, home) = (base.join("project"), base.join("out"), base.join("home"));
    std::fs::create_dir_all(root.join("pkg")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let write = |rel: &str, text: &str| std::fs::write(root.join(rel), text).unwrap();
    write(
        "pkg/parser.py",
        "def parse_all(paths):\n    return [parse(p) for p in paths]\n\n\ndef parse(path):\n    return Report(path)\n\n\nclass Report:\n    def __init__(self, path):\n        self.path = path\n\n    def render(self):\n        return str(self.path)\n",
    );
    write(
        "pkg/main.py",
        "from pkg.parser import parse_all\n\n\ndef main():\n    return [r.render() for r in parse_all(['a'])]\n",
    );
    write("pkg/util.py", "def helper():\n    return 2\n");
    write(
        "README.md",
        "# Parser\n\nCall `parse_all()` and then `Report.render()`.\n",
    );
    let mut log = vec![];
    for _ in 0..3 {
        log.push(update(&root, &out, &home));
    }
    let (before, _) = rows(&out);
    write(
        "pkg/util.py",
        "def helper():\n    return 2\n\n\ndef twice():\n    return helper() * 2\n",
    );
    log.push(update(&root, &out, &home));
    let (incremental, g1) = rows(&out);
    log.push(update(&root, &out, &home));
    let (full, g2) = rows(&out);
    let only_inc: Vec<_> = incremental.difference(&full).collect();
    let only_full: Vec<_> = full.difference(&incremental).collect();
    let only_before: Vec<_> = before.difference(&incremental).collect();
    panic!(
        "DIAG\nlog: {log:#?}\ngraph attrs equal: {}\ng1: {g1}\ng2: {g2}\nonly incremental:\n{only_inc:#?}\nonly full:\n{only_full:#?}\nonly before edit:\n{only_before:#?}",
        g1 == g2
    );
}
