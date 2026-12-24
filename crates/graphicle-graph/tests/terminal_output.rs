//! Headings, symbols and file names of a repository are printed without the
//! control sequences they hold; JSON keeps its bytes.
use serde_json::{Value, json};
use std::fs;

const LABEL: &str = "Setup\u{1b}]52;c;eA==\u{7} one\u{9b}2J\u{202e}";
const FILE: &str = "docs/x\u{1b}[2J\u{85}\u{2066}.md";

struct World {
    _dir: tempfile::TempDir,
    graph: String,
}
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(".graphicle");
    fs::create_dir_all(&out).unwrap();
    let node = |id: &str, label: &str, line: usize| {
        json!({"id": id, "label": label, "source_file": FILE, "file_type": "code",
            "source_location": format!("L{line}"), "community": 0})
    };
    let edge = |source: &str, target: &str| {
        json!({"source": source, "target": target, "relation": "calls", "source_file": FILE,
            "source_location": "L3", "confidence": "EXTRACTED"})
    };
    let graph = out.join("graph.json");
    fs::write(
        &graph,
        json!({"directed": true, "multigraph": false, "graph": {},
            "nodes": [node("a", LABEL, 1), node("b", &format!("two{LABEL}"), 2)],
            "links": [edge("a", "b"), edge("b", "a")]})
        .to_string(),
    )
    .unwrap();
    World {
        graph: graph.display().to_string(),
        _dir: dir,
    }
}
fn run(args: &[&str]) -> graphicle::cli::Output {
    graphicle::cli::run(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
}
/// Whether a terminal does more with `text` than show it.
fn acts(text: &str) -> bool {
    text.chars().any(|c| {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

#[test]
fn lookups_print_names_without_control_sequences() {
    let world = world();
    for command in [
        &["def", "a"][..],
        &["callers", "a"],
        &["callees", "a"],
        &["chain", "a", "b"],
        &["importers", FILE],
        &["tests", "a"],
        &["outline", FILE],
        &["explain", "a"],
        &["query", "setup"],
        &["path", "a", "b"],
        &["affected", "a"],
        &["retrieve", "setup"],
        // Ambiguous and unknown names are quoted back.
        &["explain", "setup"],
        &["section", "setup\u{1b}[2J"],
        &["path", "setup", "nothing\u{1b}[2J"],
        &["affected", "nothing\u{1b}[2J"],
        &["no-such-command\u{1b}[2J"],
    ] {
        let mut args = command.to_vec();
        args.extend(["--graph", &world.graph]);
        let out = run(&args);
        assert!(!acts(&out.stdout), "{command:?}: {:?}", out.stdout);
        assert!(!acts(&out.stderr), "{command:?}: {:?}", out.stderr);
    }
    let out = run(&["outline", FILE, "--graph", &world.graph]).stdout;
    assert!(out.contains("Setup one"), "{out}");
}

#[test]
fn json_keeps_its_bytes() {
    let world = world();
    let out = run(&["god-nodes", "--json", "--graph", &world.graph]);
    let value: Value =
        serde_json::from_str(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stdout));
    assert!(value.to_string().contains("eA=="), "{value}");
}

#[test]
fn tool_answers_are_cleaned_as_the_programs_output() {
    let world = world();
    let server = graphicle::serve::Server::new(std::path::Path::new(&world.graph));
    let call = |method: &str, params: Value| {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let answer = server.rpc(&request).unwrap();
        let part = |name: &str| answer["result"][name][0]["text"].as_str().map(String::from);
        part("content")
            .or(part("contents"))
            .unwrap_or_else(|| panic!("{answer}"))
    };
    for (tool, arguments) in [
        ("query_graph", json!({"question": "setup"})),
        ("get_node", json!({"label": "a"})),
        ("get_node", json!({"label": "nothing\u{1b}[2J\u{202e}"})),
        ("get_neighbors", json!({"label": "a"})),
        ("shortest_path", json!({"source": "a", "target": "b"})),
        ("god_nodes", json!({})),
        ("no_such_tool\u{1b}[2J", json!({})),
    ] {
        let text = call("tools/call", json!({"name": tool, "arguments": arguments}));
        assert!(!acts(&text), "{tool}: {text:?}");
    }
    let report = std::path::Path::new(&world.graph).with_file_name("GRAPH_REPORT.md");
    fs::write(report, format!("# {LABEL}\n")).unwrap();
    let text = call("resources/read", json!({"uri": "graphicle-graph://report"}));
    assert!(!acts(&text) && text.contains("Setup one"), "{text:?}");
}
