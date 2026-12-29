//! Hosted mode outside a request: the background workers of `serve
//! --public-origin` and a separate `graphicle worker` with `GRAPHICLE_HOSTED`
//! refuse the loopback model that a workspace stored, and still call the one
//! of whoever runs the program.
use axum::{Json, Router, extract::State, routing::post};
use graphicle_runtime::{
    model, settings,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

const HOSTED: &str = "GRAPHICLE_HOSTED";
const HOSTS: &str = "GRAPHICLE_PROVIDER_HTTP_HOSTS";

async fn embeddings(State(calls): State<Arc<AtomicUsize>>, Json(body): Json<Value>) -> Json<Value> {
    calls.fetch_add(1, Ordering::SeqCst);
    let inputs = body["input"].as_array().unwrap();
    Json(json!({
        "data":(0..inputs.len()).map(|index|json!({"index":index,"embedding":[1.0, 0.5]})).collect::<Vec<_>>(),
        "usage":{"prompt_tokens":inputs.len()}
    }))
}

/// A data folder with one queued `embed` job, whose model answers on
/// loopback and counts its calls.
struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    workspace: String,
    key: String,
    project: String,
    job: String,
    calls: Arc<AtomicUsize>,
    model: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.model.abort();
    }
}

impl Fixture {
    /// The model is the operator's (`models.json`) or the workspace's own.
    async fn new(operators: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/embeddings", post(embeddings))
            .with_state(calls.clone());
        let model = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::TempDir::new().unwrap();
        let data = dir.path().join("data");
        let store = Store::open(&data).unwrap();
        let created = store.create_workspace("Hosted worker").unwrap();
        let (workspace, key) = (
            s(&created, "id").to_string(),
            s(&created, "capability").to_string(),
        );
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"fixture","name":"Fixture"}),
            )
            .unwrap();
        let project = s(&project, "id").to_string();
        let connector = store
            .connector_add(
                &workspace,
                &key,
                &json!({
                    "repository_id":project,"kind":"jsonl","name":"Imported notes",
                    "config":{"acl":{"workspace_readers":true,"credentials":[]}}
                }),
            )
            .unwrap();
        store
            .import_documents(
                &workspace,
                &key,
                &json!({
                    "repository_id":project,"connector_id":connector["id"],"mode":"snapshot",
                    "documents":[{"id":"source-1","title":"Note","content":"route"}]
                }),
            )
            .unwrap();
        let profile = json!({
            "protocol":"chat","base_url":format!("http://{address}/v1"),
            "model":"fixture","input_limit":1000
        });
        let mut config = model::Config::default();
        if operators {
            let written = json!({"default_model":"m","embedding_model":"m","models":{"m":profile}});
            std::fs::write(data.join("models.json"), written.to_string()).unwrap();
            config = serde_json::from_value(written).unwrap();
        } else {
            // Stored before the server was hosted, or by an earlier version.
            settings::configure(
                &store,
                &workspace,
                &key,
                &config,
                &json!({"name":"m","profile":profile,"default":true,"embedding":true}),
            )
            .unwrap();
        }
        let job = store
            .enqueue(
                &workspace,
                &key,
                &json!({"repository_id":project,"kind":"embed","max_calls":1}),
                &config,
            )
            .unwrap();
        let job = s(&job, "id").to_string();
        Self {
            dir,
            store,
            workspace,
            key,
            project,
            job,
            calls,
            model,
        }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut command, self.dir.path())
            .current_dir(self.dir.path())
            .arg("--data-dir")
            .arg(self.dir.path().join("data"))
            .args(args)
            .env_remove(HOSTED)
            .env_remove(HOSTS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command
    }
    /// `graphicle worker --once` with `environment`: whether it succeeded,
    /// and its standard error.
    async fn work(&self, environment: &[(&str, &str)]) -> (bool, String) {
        let mut command = self.command(&["worker", "--once"]);
        command.envs(environment.iter().copied());
        let child = crate::fork_guard::spawn(&mut command).unwrap();
        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
    fn job(&self) -> Value {
        self.store
            .job_status(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.project,"job_id":self.job}),
            )
            .unwrap()
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    /// The job once `serve --public-origin` has taken it and is done with
    /// the attempt.
    async fn served(&self) -> Value {
        struct Stop(std::process::Child);
        impl Drop for Stop {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut command = self.command(&[
            "serve",
            "--port",
            "0",
            "--public-origin",
            "https://memory.example.com",
        ]);
        let _server = Stop(crate::fork_guard::spawn(command.stderr(Stdio::null())).unwrap());
        let began = Instant::now();
        loop {
            let job = self.job();
            if !["queued", "running"].contains(&s(&job, "state")) {
                return job;
            }
            assert!(began.elapsed() < Duration::from_secs(120), "{job}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_worker_told_it_is_hosted_refuses_a_workspaces_loopback_model() {
    let stored = Fixture::new(false).await;
    let (ok, stderr) = stored.work(&[(HOSTED, "yes")]).await;
    assert!(!ok && stderr.contains(HOSTED), "{stderr}");
    stored.work(&[(HOSTED, "1")]).await;
    let job = stored.job();
    assert_eq!(stored.calls(), 0, "{job}");
    assert!(s(&job, "error").contains("Hosted mode"), "{job}");

    // A host the operator lists for model profiles serves workspaces too.
    let listed = Fixture::new(false).await;
    let (ok, stderr) = listed.work(&[(HOSTED, "1"), (HOSTS, "127.0.0.1")]).await;
    assert!(ok, "{stderr}");
    assert_eq!(listed.job()["state"], "complete", "{}", listed.job());

    // A worker on the user's own machine keeps the ordinary rule.
    let local = Fixture::new(false).await;
    let (ok, stderr) = local.work(&[]).await;
    assert!(ok, "{stderr}");
    assert_eq!(local.job()["state"], "complete", "{}", local.job());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hosted_worker_calls_the_operators_loopback_model() {
    let own = Fixture::new(true).await;
    let (ok, stderr) = own.work(&[(HOSTED, "true")]).await;
    assert!(ok, "{stderr}");
    let job = own.job();
    assert_eq!(job["state"], "complete", "{job}");
    assert_eq!(own.calls(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_background_workers_of_a_hosted_server_follow_the_same_rule() {
    let stored = Fixture::new(false).await;
    let job = stored.served().await;
    assert_eq!(stored.calls(), 0, "{job}");
    assert!(s(&job, "error").contains("Hosted mode"), "{job}");

    let own = Fixture::new(true).await;
    let job = own.served().await;
    assert_eq!(job["state"], "complete", "{job}");
    assert_eq!(own.calls(), 1);
}
