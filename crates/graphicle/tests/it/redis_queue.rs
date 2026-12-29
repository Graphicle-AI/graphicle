//! What the coordinator and `graphicle redis-worker` find out from the queue before a model
//! call, against a stand-in Redis that answers a few commands.
use graphicle_runtime::{
    distributed,
    jobs::Worker,
    local, model,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

type Seen = Arc<Mutex<Vec<String>>>;

/// A stand-in Redis. `refused` gets an error reply; the commands it was sent are kept.
async fn redis(refused: &'static str, error: &'static str) -> (String, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut read = BufReader::new(read);
                while let Some(command) = command(&mut read).await {
                    let name = command[0].to_ascii_uppercase();
                    let reply = match name.as_str() {
                        name if name == refused => format!("-{error}\r\n"),
                        "XLEN" | "DEL" => ":0\r\n".into(),
                        "GET" | "GETDEL" | "XREADGROUP" => "$-1\r\n".into(),
                        "EXEC" => "*0\r\n".into(),
                        _ => "+OK\r\n".into(),
                    };
                    log.lock().unwrap().push(name);
                    if write.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (format!("redis://{address}/0"), seen)
}

/// The next command: an array of bulk strings.
async fn command(read: &mut (impl AsyncBufReadExt + Unpin)) -> Option<Vec<String>> {
    let mut line = String::new();
    read.read_line(&mut line).await.ok()?;
    let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
    let mut parts = Vec::with_capacity(count);
    for _ in 0..count {
        let mut line = String::new();
        read.read_line(&mut line).await.ok()?;
        let length: usize = line.trim().strip_prefix('$')?.parse().ok()?;
        let mut part = vec![0; length + 2];
        read.read_exact(&mut part).await.ok()?;
        part.truncate(length);
        parts.push(String::from_utf8_lossy(&part).into_owned());
    }
    Some(parts)
}

fn profile() -> model::Profile {
    serde_json::from_value(json!({
        "protocol": "chat",
        "base_url": "http://127.0.0.1:1",
        "model": "fixture",
        "input_limit": 16000,
        "output_limit": 2048
    }))
    .unwrap()
}

/// A stream that no worker of this release and model profile has ever read is refused at once.
/// Before, the job waited until its request had expired.
#[tokio::test]
async fn a_job_without_a_queue_worker_fails_before_it_is_queued() {
    let (endpoint, seen) = redis("XINFO", "ERR no such key").await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("source");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("rules.md"), "Ship only after review.\n").unwrap();
    let store = Store::open(dir.path().join("store")).unwrap();
    let mut session = local::session(&store, true).unwrap();
    let synced = local::sync(&store, &mut session, &root, None).unwrap();
    let (ws, key) = (session.workspace, session.capability);
    let args = |mut value: Value| {
        value["repository_id"] = json!(s(&synced, "repository_id"));
        value
    };
    let secret = store
        .put_credential(&ws, &key, &json!({"name": "queue", "value": "fixture"}))
        .unwrap();
    let queue = json!({
        "endpoint": endpoint,
        "namespace": "jobs",
        "credential_ref": secret["credential_ref"]
    });
    distributed::configure(&store, &ws, &key, &args(json!({"config": queue}))).unwrap();
    let mut config = model::Config::default();
    config.models.insert("m".into(), profile());
    config.default_model = Some("m".into());
    let worker = Worker::new(store.clone(), config.clone()).unwrap();
    let job = store
        .enqueue(
            &ws,
            &key,
            &args(json!({"kind": "basic", "question": "When can we ship?", "dispatch": "redis", "max_calls": 1})),
            &config,
        )
        .unwrap();
    worker.once().await.unwrap();
    let status = store
        .job_status(&ws, &key, &args(json!({"job_id": job["id"]})))
        .unwrap();
    assert!(
        status
            .to_string()
            .contains("No queue worker serves this model"),
        "{status}"
    );
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|name| name == "XINFO"), "{seen:?}");
    assert!(!seen.iter().any(|name| name == "XADD"), "{seen:?}");
}

/// A worker whose queue user may not store an answer stops before it takes a request, so no
/// model call is paid for and lost.
#[tokio::test]
async fn a_worker_that_may_not_store_answers_takes_no_request() {
    let (endpoint, seen) = redis(
        "EVAL",
        "NOPERM this user has no permissions to run the 'eval' command",
    )
    .await;
    let queue = distributed::Queue {
        endpoint,
        namespace: "jobs".into(),
        username: None,
        credential_ref: "GRAPHICLE_REDIS_PASSWORD".into(),
    };
    let error = distributed::consume(&queue, "fixture", &profile(), None, true)
        .await
        .unwrap_err();
    assert!(
        error.message.contains("cannot store results"),
        "{}",
        error.message
    );
    let seen = seen.lock().unwrap();
    assert!(!seen.iter().any(|name| name == "XREADGROUP"), "{seen:?}");
}

/// A queue belongs to one workspace: its projects share it, another workspace is refused, and a
/// queue of the same name on another server is another queue.
#[test]
fn projects_of_one_workspace_share_a_queue() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let configure = |workspace: &Value, project: &str, endpoint: &str| {
        let (ws, key) = (s(workspace, "id"), s(workspace, "capability"));
        let project = store
            .register(ws, key, &json!({"project_key": project, "name": project}))
            .unwrap();
        let secret = store
            .put_credential(ws, key, &json!({"name": "queue", "value": "fixture"}))
            .unwrap();
        distributed::configure(
            &store,
            ws,
            key,
            &json!({
                "repository_id": project["id"],
                "config": {
                    "endpoint": endpoint,
                    "namespace": "fleet",
                    "credential_ref": secret["credential_ref"]
                }
            }),
        )
    };
    let first = store.create_workspace("First").unwrap();
    let second = store.create_workspace("Second").unwrap();
    configure(&first, "one", "rediss://queue.example.com/0").unwrap();
    configure(&first, "two", "rediss://queue.example.com/0").unwrap();
    let refused = configure(&second, "three", "rediss://Queue.example.com:6379").unwrap_err();
    assert!(
        refused.message.contains("not available"),
        "{}",
        refused.message
    );
    for word in ["workspace", "project", "First"] {
        assert!(!refused.message.contains(word), "{}", refused.message);
    }
    configure(&second, "three", "rediss://other.example.com/0").unwrap();
}
