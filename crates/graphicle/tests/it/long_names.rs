//! A question does not end the server, however long a name it asks for: a
//! reader's `graph.navigate` with a dotted name of thousands of parts, on a
//! project whose graph has declarations that hold each other in a circle, is
//! answered, and the server answers the next question. The requests run in a
//! child process, since a stack overflow ends the process it happens in.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use graphicle_runtime::{
    api::{App, router},
    model,
    store::{Store, s},
};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Keys that hold each other: the graph names a key by its own and its
/// parent's name, so the inner `alpha` and `beta` are the outer ones.
const CIRCLE: &str = r#"{"alpha":{"beta":{"gamma":{"alpha":{"beta":{}}}}}}"#;

async fn command(app: &Router, url: &str, key: &str, body: &Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(url)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("x-workspace-capability", key)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

const CHILD: &str = "GRAPHICLE_LONG_NAMES";

#[tokio::test]
async fn long_names_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    crate::edition_setup();
    let dir = tempfile::TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Names").unwrap();
    let (workspace, owner) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
    let project = store
        .register(
            &workspace,
            &owner,
            &json!({"project_key":"names","name":"Names"}),
        )
        .unwrap();
    let repo = s(&project, "id").to_string();
    let snapshot = store
        .project_status(&workspace, &owner, &json!({"repository_id":repo}))
        .unwrap()["repository"]["snapshot"]
        .clone();
    let begin = store
        .sync_prepare(
            &workspace,
            &owner,
            &json!({"repository_id":repo,"expected_snapshot":snapshot,"manifest":[{"path":"package.json",
                "sha256":graphicle_memory::text::sha256(CIRCLE.as_bytes()),"bytes":CIRCLE.len()}]}),
        )
        .unwrap();
    let sync = json!({"repository_id":repo,"sync_id":begin["sync_id"],
        "files":[{"path":"package.json","content":CIRCLE}]});
    store.sync_upload(&workspace, &owner, &sync).unwrap();
    store
        .sync_commit(
            &workspace,
            &owner,
            &json!({"repository_id":repo,"sync_id":begin["sync_id"]}),
        )
        .unwrap();
    store.graph_project(&workspace, &owner, &repo).unwrap();
    let reader = store
        .grant(
            &workspace,
            &owner,
            &json!({"role":"reader","label":"Reader"}),
        )
        .unwrap();
    let reader = s(&reader, "capability").to_string();
    let app = router(App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap());
    let url = format!("/v1/workspaces/{workspace}/repos/{repo}/commands");
    // The circle is there, or the test would show nothing.
    let short = json!({"operation":"graph.navigate","arguments":{"tool":"get_node",
        "label":"alpha.beta.gamma.alpha.beta"}});
    let (status, answer) = command(&app, &url, &reader, &short).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(
        !s(&answer, "text").starts_with("No node matching"),
        "{answer}"
    );
    let long = "alpha.beta.gamma.".repeat(100_000);
    let arguments = [
        json!({"tool":"get_node","label":format!("{long}alpha")}),
        json!({"tool":"get_neighbors","label":format!("{long}alpha")}),
        json!({"tool":"query_graph","question":format!("{long}alpha")}),
        json!({"tool":"query_graph","question":"beta","seeds":[format!("{long}alpha")]}),
        json!({"tool":"shortest_path","source":format!("{long}alpha"),"target":"beta"}),
    ];
    for arguments in arguments {
        let tool = arguments["tool"].clone();
        let body = json!({"operation":"graph.navigate","arguments":arguments});
        let (status, answer) = command(&app, &url, &reader, &body).await;
        println!("{tool}: {status}, {} bytes", answer.to_string().len());
        assert!(
            answer.to_string().len() < 100_000,
            "{tool}: the answer repeats the name"
        );
        let (status, _) = command(&app, &url, &reader, &short).await;
        assert_eq!(status, StatusCode::OK, "after {tool}");
    }
    println!("all answered");
}

#[test]
fn a_very_long_name_is_answered_and_the_server_goes_on() {
    let _forking = crate::fork_guard::forking();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "long_names::long_names_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && text.contains("all answered"),
        "{:?}\n{text}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
}
