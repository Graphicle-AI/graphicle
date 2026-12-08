// Adapted from Graphify 0.9.123 (7fae1535), Apache-2.0; see NOTICE.md.
// Upstream: tests/test_claude_cli_backend.py
//! GRAPHICLE_CLAUDE_CLI_ARGS passes shell-quoted extra flags to the
//! Claude CLI on both call paths (#1743).
use serde_json::{Value, json};

fn plan(env: Value, plain: bool) -> Value {
    graphicle::dispatch(&json!({
        "operation": "llm", "function": "request_plan",
        "env": env, "backend": "claude-cli", "user_message": "label", "plain": plain,
    }))
    .unwrap_or_else(|e| json!({"error": e.to_string()}))
}

#[test]
fn claude_cli_extra_arguments_are_passed_through() {
    let env = json!({"GRAPHICLE_CLAUDE_CLI_ARGS": "--strict-mcp-config --mcp-config '{\"mcpServers\":{}}'"});
    for plain in [true, false] {
        let p = plan(env.clone(), plain);
        let args = p["value"]["cli_args"].as_array().unwrap().clone();
        let at = args
            .iter()
            .position(|a| a == "--strict-mcp-config")
            .unwrap_or_else(|| panic!("{p}"));
        assert_eq!(args[at + 1], "--mcp-config");
        assert_eq!(args[at + 2], "{\"mcpServers\":{}}");
        assert_eq!(
            &args[..4],
            &[
                json!("-p"),
                json!("--output-format"),
                json!("json"),
                json!("--no-session-persistence")
            ]
        );
    }
}

#[test]
fn claude_cli_unbalanced_arguments_are_an_error() {
    let p = plan(
        json!({"GRAPHICLE_CLAUDE_CLI_ARGS": "--mcp-config '{"}),
        true,
    );
    assert!(p.to_string().contains("GRAPHICLE_CLAUDE_CLI_ARGS"), "{p}");
}
