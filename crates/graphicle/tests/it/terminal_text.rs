//! Text of a project, of its client files and of a model reaches a terminal
//! without control sequences: every readable view
//! (`GRAPHICLE_OUTPUT=text` stands in for a terminal) shows the words and
//! none of the bytes a terminal acts on, and standard error the same. What a
//! program reads (JSON, a pack written to a pipe) keeps every byte.
use axum::{Router, extract::State, routing::post};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

/// Sets the clipboard, as many terminals understand it.
const CLIPBOARD: &str = "\u{1b}]52;c;ZWNobyBoaQ==\u{7}";
/// Erases the line and moves up, and turns the text red.
const MOVES: &str = "\u{1b}[2K\u{1b}[1A\u{1b}[38;5;196m";
/// The same clipboard sequence in one-character (C1) introducers.
const EIGHT_BIT: &str = "\u{9d}52;c;ZWNobyBoaQ==\u{9c}\u{9b}2J";
/// Writes the rest of the line from right to left.
const BACKWARDS: &str = "\u{202e}";

fn hostile() -> String {
    format!("{CLIPBOARD}{MOVES}{EIGHT_BIT}{BACKWARDS}\u{7f}\u{8}")
}

/// Every character of `text` that a terminal acts on, line ends and tabs
/// aside.
fn acting(text: &str) -> Vec<char> {
    text.chars()
        .filter(|&c| {
            (c.is_control() && c != '\n' && c != '\t')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
}

impl Fixture {
    /// A synced project whose files, file names and client entry hold the
    /// sequences.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        let project = root.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let bad = hostile();
        std::fs::write(
            project.join("src/login.py"),
            format!(
                "def login(user):\n    # Save changes {bad} before login starts\n    return start(\"Save changes{bad}\")\n"
            ),
        )
        .unwrap();
        std::fs::write(
            project.join("README.md"),
            format!("# Login\n\nThe login {bad}keeps a session after `login()`.\n"),
        )
        .unwrap();
        // No PDF, so every sync lists its name as skipped. (Windows allows no
        // such name.)
        let name = if cfg!(windows) {
            "skipped.pdf".to_string()
        } else {
            format!("{CLIPBOARD}{MOVES}skipped.pdf")
        };
        std::fs::write(project.join(name), "not a PDF").unwrap();
        std::fs::write(
            project.join(".mcp.json"),
            json!({"mcpServers":{format!("entry{bad}name"):
                {"command":"graphicle",
                    "args":["--data-dir",root.join("data"),"mcp","--project","."]}}})
            .to_string(),
        )
        .unwrap();
        let fixture = Self { _dir: dir, root };
        let synced = fixture.run(&["sync"], &[]);
        assert!(synced.status.success(), "{}", lossy(&synced.stderr));
        fixture
    }
    fn project(&self) -> PathBuf {
        self.root.join("project")
    }
    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let home = self.root.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        command
            .current_dir(self.project())
            .arg("--data-dir")
            .arg(self.root.join("data"))
            .args(args);
        crate::child_env::isolate(&mut command, &home, &[], "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (name, value) in env {
            command.env(name, value);
        }
        command
    }
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        crate::fork_guard::spawn(&mut self.command(args, env))
            .unwrap()
            .wait_with_output()
            .unwrap()
    }
    fn text(&self, args: &[&str]) -> Output {
        self.run(args, &[("GRAPHICLE_OUTPUT", "text")])
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn readable_views_hold_no_control_sequences() {
    let fixture = Fixture::new();
    for (args, words) in [
        (&["sync"][..], &["skipped.pdf: "][..]),
        (&["status"], &["entry", "name"]),
        (&["doctor"], &["entry", "name"]),
        (&["context", "how does login work"], &["session after"]),
        (&["ask", "how does login work"], &["session after"]),
        (
            &["pixel", "--text", "Save changes"],
            &["src/login.py", "before login starts"],
        ),
    ] {
        let output = fixture.text(args);
        let (out, err) = (lossy(&output.stdout), lossy(&output.stderr));
        for word in words {
            assert!(out.contains(word), "{args:?} lacks {word:?}: {out:?}{err}");
        }
        assert_eq!(acting(&out), Vec::<char>::new(), "{args:?}: {out:?}");
        assert_eq!(acting(&err), Vec::<char>::new(), "{args:?}: {err:?}");
        assert!(!out.contains("ZWNobyBoaQ"), "{args:?}: {out:?}");
    }
}

#[test]
fn an_error_holds_no_control_sequences() {
    let fixture = Fixture::new();
    let file = format!("missing{CLIPBOARD}{EIGHT_BIT}{BACKWARDS} folder/pack.md");
    let output = fixture.run(&["pack", "login", "--out", &file], &[]);
    assert!(!output.status.success());
    let err = lossy(&output.stderr);
    assert!(
        err.starts_with("graphicle: Cannot write missing folder/pack.md"),
        "{err:?}"
    );
    assert_eq!(acting(&err), Vec::<char>::new(), "{err:?}");
}

/// JSON and a pack in a pipe are read by programs: every byte stays.
#[test]
fn what_a_program_reads_keeps_its_bytes() {
    let fixture = Fixture::new();
    let context = fixture.run(&["context", "how does login work"], &[]);
    assert!(context.status.success(), "{}", lossy(&context.stderr));
    let value: Value = serde_json::from_slice(&context.stdout).unwrap();
    // One-character controls and direction marks are not escaped by JSON.
    assert!(
        lossy(&context.stdout).contains(&format!("{EIGHT_BIT}{BACKWARDS}")),
        "{value}"
    );
    for env in [&[][..], &[("GRAPHICLE_OUTPUT", "text")][..]] {
        let pack = fixture.run(&["pack", "how does login work", "--budget", "4000"], env);
        assert!(pack.status.success(), "{}", lossy(&pack.stderr));
        assert!(
            lossy(&pack.stdout).contains(&hostile()),
            "{:?}",
            lossy(&pack.stdout)
        );
    }
}

/// A streaming chat server whose answer holds a sequence cut in two.
async fn stream(State(pieces): State<Vec<String>>) -> ([(&'static str, &'static str); 1], String) {
    let mut events = String::new();
    for piece in &pieces {
        let event = json!({"model":"m\u{1b}[31m","choices":[{"delta":{"content":piece}}]});
        events.push_str(&format!("data: {event}\n\n"));
    }
    let last = json!({"model":"m","choices":[{"delta":{},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":10,"completion_tokens":5}});
    events.push_str(&format!("data: {last}\n\ndata: [DONE]\n\n"));
    ([("content-type", "text/event-stream")], events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_streamed_answer_holds_no_sequence_cut_between_its_pieces() {
    let fixture = Fixture::new();
    let (first, second) = CLIPBOARD.split_at(9);
    let pieces: Vec<String> = [
        "Login starts in ",
        "\u{1b}",
        "[2J",
        "src/login.py:1",
        first,
        second,
        " and ends\u{9b}",
        "1A there.\u{202e}",
        "\u{1b}[",
    ]
    .iter()
    .map(|piece| piece.to_string())
    .collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/chat/completions", post(stream))
        .with_state(pieces.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let models = fixture.root.join("models.json");
    std::fs::write(
        &models,
        json!({"default_model":"m","models":{"m":{"protocol":"chat",
            "base_url":format!("http://{address}/v1"),"model":"m",
            "input_limit":60_000,"output_limit":2_000}}})
        .to_string(),
    )
    .unwrap();
    let models = models.to_str().unwrap().to_string();
    let asked = tokio::task::spawn_blocking(move || {
        let args = |json: bool| {
            let mut args = vec!["--config", &models, "ask", "--pack", "--budget", "4000"];
            if json {
                args.push("--json");
            }
            args.push("how does login work");
            args
        };
        (fixture.text(&args(false)), fixture.run(&args(true), &[]))
    });
    let (text, json) = asked.await.unwrap();
    server.abort();
    let (out, err) = (lossy(&text.stdout), lossy(&text.stderr));
    assert!(text.status.success(), "{err}");
    assert!(
        out.starts_with("Login starts in src/login.py:1 and ends there."),
        "{out:?}"
    );
    assert_eq!(acting(&out), Vec::<char>::new(), "{out:?}");
    assert_eq!(acting(&err), Vec::<char>::new(), "{err:?}");
    // The JSON answer is the model's own text.
    let value: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["answer"], pieces.concat());
}

/// The wiki check's readable report names what a manifest and an article of
/// the project hold.
#[test]
fn a_wiki_report_holds_no_control_sequences() {
    let fixture = Fixture::new();
    let wiki: &Path = &fixture.project().join(".graphicle/wiki/written");
    std::fs::create_dir_all(wiki).unwrap();
    let slug = format!("old{EIGHT_BIT}{BACKWARDS}");
    std::fs::write(
        wiki.join("manifest.json"),
        json!({"articles":{slug.as_str():{"digest":"x"}}}).to_string(),
    )
    .unwrap();
    std::fs::write(wiki.join(format!("{slug}.md")), "See src/none.py:4.\n").unwrap();
    let output = fixture.text(&["wiki", "check", "--no-model"]);
    let out = lossy(&output.stdout);
    assert!(output.status.success(), "{}", lossy(&output.stderr));
    assert!(out.contains("area gone: old"), "{out:?}");
    assert!(out.contains("src/none.py:4"), "{out:?}");
    assert_eq!(acting(&out), Vec::<char>::new(), "{out:?}");
}
