//! Forgetting reaches the shared embedding cache: the vectors of a forgotten
//! document's passages go, in every version its store holds, and the vectors
//! of other texts stay. A test binary of its own, because it names the cache
//! for the whole process.
use axum::{Json, Router, routing::post};
use graphicle_runtime::{
    embedding_cache,
    jobs::Worker,
    model,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::path::Path;

async fn embeddings(Json(body): Json<Value>) -> Json<Value> {
    let inputs: Vec<String> = serde_json::from_value(body["input"].clone()).unwrap();
    Json(json!({
        "data":inputs.iter().enumerate().map(|(index, input)| json!({
            "index":index,"embedding":[input.len() as f64, 1.5]
        })).collect::<Vec<_>>(),
        "usage":{"prompt_tokens":1}
    }))
}

struct Server(tokio::task::JoinHandle<()>);
impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Project {
    store: Store,
    workspace: String,
    key: String,
    repo: String,
    connector: String,
}

impl Project {
    fn new(directory: &Path) -> Self {
        let store = Store::open(directory).unwrap();
        let ws = store.create_workspace("Cache").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"cache","name":"Cache"}),
            )
            .unwrap();
        let repo = s(&project, "id").to_string();
        let connector = store
            .connector_add(
                &workspace,
                &key,
                &json!({"repository_id":repo,"kind":"jsonl","name":"Chat",
                    "config":{"acl":{"workspace_readers":true,"credentials":[]}}}),
            )
            .unwrap();
        Self {
            store,
            workspace,
            key,
            repo,
            connector: s(&connector, "id").to_string(),
        }
    }
    fn import(&self, id: &str, title: &str, content: &str) {
        self.store
            .import_documents(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"connector_id":self.connector,
                    "documents":[{"id":id,"title":title,"content":content}]}),
            )
            .unwrap();
    }
    async fn embed(&self, config: &model::Config) {
        let job = self
            .store
            .enqueue(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"kind":"embed","max_calls":8}),
                config,
            )
            .unwrap();
        let worker = Worker::new(self.store.clone(), config.clone()).unwrap();
        assert!(worker.once().await.unwrap());
        let status = self
            .store
            .job_status(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"job_id":job["id"]}),
            )
            .unwrap();
        assert_eq!(status["state"], "complete", "{status}");
        assert_eq!(status["result"]["complete"], true, "{status}");
    }
    fn maintain(&self, operation: &str, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repo);
        self.store
            .maintain(&self.workspace, &self.key, operation, &args)
            .unwrap()
    }
}

#[tokio::test]
async fn forgetting_removes_the_cached_vectors_of_the_forgotten_text() {
    let cache_directory = tempfile::TempDir::new().unwrap();
    // This test binary holds a single test, so the variable cannot leak.
    unsafe {
        std::env::set_var(
            embedding_cache::ENV,
            cache_directory.path().join("vectors.sqlite"),
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route("/v1/embeddings", post(embeddings));
    let _server = Server(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    }));
    let config: model::Config = serde_json::from_value(json!({
        "default_model":"fixture","embedding_model":"fixture","models":{"fixture":{
            "protocol":"chat","base_url":format!("http://{address}/v1"),
            "model":"fixture","input_limit":4000
        }}
    }))
    .unwrap();
    let key = model::key(&config.models["fixture"]);
    let cached = |text: &str| {
        embedding_cache::Cache::open(&cache_directory.path().join("vectors.sqlite"), &key)
            .unwrap()
            .get(text)
            .unwrap()
            .is_some()
    };

    let directory = tempfile::TempDir::new().unwrap();
    let project = Project::new(directory.path());
    // Long enough for several passages, and changed once.
    let long =
        "I told the clinic about my allergy to penicillin and they wrote it down.\n".repeat(80);
    project.import("clinic", "First visit", "I am allergic to penicillin.");
    project.import("garden", "Garden", "The roses need water on Mondays.");
    project.embed(&config).await;
    project.import("clinic", "Second visit", &long);
    project.embed(&config).await;
    assert!(cached("First visit\nI am allergic to penicillin."));
    assert!(cached("Garden\nThe roses need water on Mondays."));

    let receipt = project.maintain(
        "source.forget",
        json!({"connector_id":project.connector,"document_ids":["clinic"]}),
    )["receipt"]
        .clone();
    assert_eq!(receipt["verified_local"], true, "{receipt:#}");
    assert!(!cached("First visit\nI am allergic to penicillin."));
    let removed = &receipt["removed"]["derived"]["embedding_cache"];
    // The first version's passage and every passage of the second.
    assert!(removed["texts"].as_u64().unwrap() >= 3, "{receipt:#}");
    // How many entries went would tell what other workspaces embedded.
    assert_eq!(removed["cleaned"], true, "{receipt:#}");
    assert_eq!(removed.as_object().unwrap().len(), 2, "{receipt:#}");
    assert!(cached("Garden\nThe roses need water on Mondays."));

    // A document deleted at its source, then pruned.
    project.import("roof", "Roof", "The roof leaks above the study.");
    project.embed(&config).await;
    assert!(cached("Roof\nThe roof leaks above the study."));
    project
        .store
        .import_documents(
            &project.workspace,
            &project.key,
            &json!({"repository_id":project.repo,"connector_id":project.connector,
                "documents":[],"deleted_ids":["roof"]}),
        )
        .unwrap();
    project.maintain("storage.prune", json!({}));
    assert!(!cached("Roof\nThe roof leaks above the study."));

    // A captured turn that an earlier release stored with a credential the
    // rules now mask: cleaned when the store opens, and its old text's vector
    // goes.
    let (sessions, _) = project
        .store
        .agent_connector(&project.workspace, &project.key, &project.repo)
        .unwrap();
    let text = format!("user: log in\nassistant: npm_{}", "aB3dE6gH9".repeat(4));
    let import = |text: &str| {
        project
            .store
            .import_documents(
                &project.workspace,
                &project.key,
                &json!({"repository_id":project.repo,"connector_id":sessions,"documents":[{
                    "id":"claude-code:0f0f0f0f:0001","title":"Turn 1","content":text}]}),
            )
            .unwrap();
    };
    import(&text);
    // The vector an earlier release cached under the text as it was.
    let old = format!("Turn 1\n{text}");
    embedding_cache::Cache::open(&cache_directory.path().join("vectors.sqlite"), &key)
        .unwrap()
        .put([(old.as_str(), [1.0, 2.0].as_slice())])
        .unwrap();
    assert!(cached(&old));
    drop(Store::open(directory.path()).unwrap());
    assert!(!cached(&format!("Turn 1\n{text}")));

    // The whole project.
    let status = project
        .store
        .project_status(
            &project.workspace,
            &project.key,
            &json!({"repository_id":project.repo}),
        )
        .unwrap();
    let deleted = project.maintain(
        "project.delete",
        json!({"expected_snapshot":status["repository"]["snapshot"]}),
    );
    assert_eq!(
        deleted["receipt"]["removed"]["embedding_cache"]["cleaned"], true,
        "{deleted:#}"
    );
    assert!(!cached("Garden\nThe roses need water on Mondays."));
}
