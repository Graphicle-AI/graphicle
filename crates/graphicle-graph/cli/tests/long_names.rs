//! The MCP server answers a question for a name of any length and goes on: a
//! dotted name of thousands of parts, on a graph whose declarations hold each
//! other in a circle, over stdio and over HTTP (a thread with the default
//! stack for each connection).
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Keys that hold each other: the graph names a key by its own and its
/// parent's name, so the inner `alpha` and `beta` are the outer ones.
const CIRCLE: &str = r#"{"alpha":{"beta":{"gamma":{"alpha":{"beta":{}}}}}}"#;

fn command(folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle-graph"));
    command
        .current_dir(folder)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", folder);
    for name in ["LD_PRELOAD", "LO_REDIRECT_IP", "SystemRoot"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("package.json"), CIRCLE).unwrap();
    let out = command(dir.path())
        .args(["extract", ".", "--code-only"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    dir
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn request(tool: &str, arguments: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}})
}

/// The questions: each names the circle `times` times over.
fn questions(times: usize) -> Vec<Value> {
    let long = format!("{}alpha", "alpha.beta.gamma.".repeat(times));
    vec![
        request("get_node", json!({"label":long})),
        request("get_neighbors", json!({"label":long})),
        request("query_graph", json!({"question":long})),
        request("query_graph", json!({"question":"beta","seeds":[long]})),
        request("shortest_path", json!({"source":long,"target":"beta"})),
    ]
}

/// Lists longer than a question takes are refused by name, for the filters of
/// a query and for the relations of `affected`; as many as it takes are used.
fn assert_lists_have_a_limit(ask: &mut dyn FnMut(&Value) -> Value) {
    let names = |n: usize| (0..n).map(|i| format!("r{i}")).collect::<Vec<_>>();
    for (tool, field, subject, refusal) in [
        (
            "query_graph",
            "context_filter",
            "question",
            "context filters",
        ),
        ("affected", "relations", "target", "relations"),
    ] {
        let mut text = |n: usize| {
            let mut arguments = json!({field: names(n)});
            arguments[subject] = json!("gamma");
            let answer = ask(&request(tool, arguments));
            let text = answer["result"]["content"][0]["text"].as_str();
            text.unwrap_or_else(|| panic!("{answer}")).to_string()
        };
        let refused = format!("error: more than 100 {refusal}; name fewer");
        for n in [101, 100_000] {
            assert_eq!(text(n), refused);
        }
        assert!(!text(100).starts_with("error"), "{tool}");
    }
}

fn short() -> Value {
    request("get_node", json!({"label":"alpha.beta.gamma.alpha.beta"}))
}

fn assert_found(answer: &Value) {
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or("");
    assert!(
        !text.is_empty() && !text.starts_with("No node matching"),
        "{answer}"
    );
}

#[test]
fn a_very_long_name_is_answered_over_stdio() {
    let dir = project();
    let mut server = Running(
        command(dir.path())
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut input = server.0.stdin.take().unwrap();
    let mut output = BufReader::new(server.0.stdout.take().unwrap());
    let mut ask = |body: &Value| -> Value {
        writeln!(input, "{body}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "the server ended");
        serde_json::from_str(&line).unwrap()
    };
    assert_found(&ask(&short()));
    for question in questions(1_000_000) {
        let answer = ask(&question);
        assert!(
            answer.to_string().len() < 100_000,
            "{}",
            question["params"]["name"]
        );
        assert_found(&ask(&short()));
    }
    assert_lists_have_a_limit(&mut ask);
}

#[test]
fn a_very_long_name_is_answered_over_http() {
    let dir = project();
    let mut server = Running(
        command(dir.path())
            .args([
                "serve",
                "--transport",
                "http",
                "--port",
                "0",
                "--json-response",
                "--stateless",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut said = BufReader::new(server.0.stderr.take().unwrap());
    let address = loop {
        let mut line = String::new();
        assert!(said.read_line(&mut line).unwrap() > 0, "no address printed");
        if let Some((_, rest)) = line.split_once("http://") {
            break rest.split('/').next().unwrap().to_string();
        }
    };
    let mut ask = |body: &Value| -> Value {
        let body = body.to_string();
        let mut stream = TcpStream::connect(&address).expect("the server ended");
        stream
            .write_all(
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
        stream.write_all(body.as_bytes()).unwrap();
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        let (_, body) = answer
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("the server ended without an answer: {answer:?}"));
        serde_json::from_str(body).unwrap_or_else(|_| panic!("{answer}"))
    };
    assert_found(&ask(&short()));
    for question in questions(100_000) {
        let answer = ask(&question);
        assert!(
            answer.to_string().len() < 100_000,
            "{}",
            question["params"]["name"]
        );
        assert_found(&ask(&short()));
    }
    assert_lists_have_a_limit(&mut ask);
}
