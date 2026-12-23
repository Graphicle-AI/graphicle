//! No request to a model carries a credential in its text, whichever feature
//! made it: every way this program calls a provider is run against a server
//! that records what arrives, a workflow is run from a stored file to the
//! request, and the sources are read for a call that goes around the one
//! place where a request is made.
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use graphicle_runtime::{
    fix,
    jobs::Worker,
    model::{self, Profile},
    outgoing::REDACTED,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// The credentials of the texts below, assembled so that none stands here.
fn credentials() -> Vec<(String, String)> {
    let github = format!("ghp_{}", "aZ3kQ9wR".repeat(5));
    let npm = format!("npm_{}", "Bx7Lm2Tq9".repeat(4));
    vec![
        (format!("remote uses {github} today"), github),
        (format!("//registry/:_authToken={npm}"), npm),
        ("DB_PASSWORD=letmeinplease".into(), "letmeinplease".into()),
        (
            "{\"client_secret\": \"q8Zr42LmXw7T\"}".into(),
            "q8Zr42LmXw7T".into(),
        ),
        (
            "redis://:s3cretPassw0rd@cache:6379/0".into(),
            "s3cretPassw0rd".into(),
        ),
        ("Cookie: sessionid=Zx81qwErTy".into(), "Zx81qwErTy".into()),
    ]
}

fn all_of_them() -> String {
    credentials()
        .iter()
        .map(|(line, _)| format!("{line}\n"))
        .collect()
}

type Seen = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

/// A server that records every request and answers with `reply`.
async fn recorder(reply: fn(&Value) -> Value) -> (String, Seen, tokio::task::JoinHandle<()>) {
    let seen: Seen = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/{*path}",
            post(
                move |State(seen): State<Seen>, headers: HeaderMap, Json(body): Json<Value>| async move {
                    let answer = reply(&body);
                    seen.lock().unwrap().push((headers, body));
                    Json(answer)
                },
            ),
        )
        .with_state(seen.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}/v1"), seen, task)
}

fn profile(protocol: &str, url: &str) -> Profile {
    serde_json::from_value(json!({"protocol":protocol,"base_url":url,"model":"m",
        "input_limit":100000,"output_limit":1000}))
    .unwrap()
}

fn assert_clean(what: &str, body: &Value) {
    let sent = body.to_string();
    for (line, secret) in credentials() {
        assert!(
            !sent.contains(&secret),
            "{what} sent the credential of {line}: {sent}"
        );
    }
    assert!(sent.contains(REDACTED), "{what} sent no such text: {sent}");
}

#[tokio::test]
async fn every_way_to_call_a_provider_sends_no_credential() {
    let (url, seen, task) = recorder(|_| json!({})).await;
    let client = model::client().unwrap();
    let text = all_of_them();
    let schema = json!({"type":"object","properties":{"answer":{"type":"string"}}});
    let input = json!({"question":"Why?","sources":[{"id":"file:.env","text":text}]});
    let key = "provider-key-1234567890";
    // What a call returns does not matter here, only what it sent.
    for protocol in [
        "chat",
        "responses",
        "anthropic",
        "gemini",
        "ollama",
        "azure_chat",
        "azure_responses",
    ] {
        let p = profile(protocol, &url);
        let _ = model::generate_with_credential(
            &client,
            &p,
            &format!("Answer. {text}"),
            &input,
            &schema,
            500,
            Some(key),
        )
        .await;
        for schema in [None, Some(&schema)] {
            let _ = model::complete(
                &p,
                Some(key),
                &format!("Answer. {text}"),
                &text,
                schema,
                500,
                None,
                &mut |_| {},
            )
            .await;
        }
        if protocol != "anthropic" {
            let _ =
                model::embed_with_credential(&client, &p, std::slice::from_ref(&text), Some(key))
                    .await;
        }
    }
    let mut counted = 0;
    for protocol in ["responses", "azure_responses"] {
        let p = profile(protocol, &url);
        let _ = model::count_input_tokens(&p, Some(key), "Answer.", &text, Some(&schema)).await;
        counted += 1;
    }
    let sent = std::mem::take(&mut *seen.lock().unwrap());
    // Three calls for each of seven protocols (a chat profile's stream may ask
    // again), six embeddings, two counts.
    assert!(sent.len() >= 7 * 3 + 6 + counted, "{}", sent.len());
    for (headers, body) in &sent {
        assert_clean("a call", body);
        assert!(!body.to_string().contains(key));
        // The program's own key is in its header, whole.
        let carried = headers
            .values()
            .filter_map(|v| v.to_str().ok())
            .filter(|v| v.ends_with(key))
            .count();
        assert_eq!(carried, 1, "{headers:?}");
    }

    // Images and what the provider made go back as they are, the text beside
    // them does not.
    let opaque = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9w".repeat(3);
    let parts = json!([
        {"type":"reasoning","id":"rs_1","encrypted_content":opaque},
        {"role":"user","content":[{"type":"input_text","text":text},
            {"type":"input_image","image_url":format!("data:image/png;base64,{opaque}")}]}]);
    let p = profile("responses", &url);
    let _ = model::complete_input(&p, "Look.", &parts, None, 500, &mut |_| {}).await;
    let _ = model::post_json(
        &p,
        "responses",
        &json!({"model":"m","input":parts}),
        std::time::Duration::from_secs(20),
    )
    .await;
    let sent = std::mem::take(&mut *seen.lock().unwrap());
    assert_eq!(sent.len(), 2);
    for (_, body) in &sent {
        assert_clean("an image call", body);
        assert_eq!(body["input"][0], parts[0]);
        assert_eq!(body["input"][1]["content"][1], parts[1]["content"][1]);
    }
    task.abort();
}

/// Every place in the program's sources that sends an HTTP request with a
/// body. In model.rs there is one, which cleans it; each of the others talks
/// to something that is no model. A new sender fails this test until someone
/// has looked at what it sends.
#[test]
fn no_source_file_sends_to_a_model_around_the_one_request() {
    const OTHERS: &[(&str, &str)] = &[
        ("atlassian.rs", "a connector asks Jira or Confluence"),
        ("connectors.rs", "a connector asks its provider"),
        (
            "graph.rs",
            "statements for the project's own graph database",
        ),
        ("oauth.rs", "a sign-in"),
        ("terminal.rs", "the app on this machine"),
        ("vector.rs", "vectors for the project's own vector database"),
    ];
    let sends = regex::Regex::new(r"\.post\(|Method::POST,|\.json\(&").unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut folders = vec![root.clone()];
    let mut found = std::collections::BTreeSet::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let name = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let source = std::fs::read_to_string(&path).unwrap();
            let source = source.split("#[cfg(test)]").next().unwrap();
            if name == "model.rs" {
                assert_eq!(source.matches("client.post(").count(), 1, "one request");
                assert_eq!(source.matches(".json(&").count(), 1, "one body");
                assert_eq!(
                    source
                        .matches("request.json(&crate::outgoing::body(body, own, credential))")
                        .count(),
                    1,
                    "the one body is cleaned"
                );
                assert_eq!(source.matches("RequestBuilder").count(), 1);
            } else if sends.is_match(source) {
                found.insert(name);
            }
        }
    }
    let known: std::collections::BTreeSet<String> =
        OTHERS.iter().map(|(name, _)| name.to_string()).collect();
    assert_eq!(
        found, known,
        "look at what a new sender sends, then list it"
    );
}

struct Project {
    _dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
    repo: String,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Outgoing").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"outgoing","name":"Outgoing"}),
            )
            .unwrap();
        let f = Self {
            _dir: dir,
            store,
            workspace,
            key,
            repo: s(&project, "id").to_string(),
        };
        let status = f
            .store
            .project_status(&f.workspace, &f.key, &f.args(json!({})))
            .unwrap();
        let manifest: Vec<Value> = files
            .iter()
            .map(|(name, text)| {
                json!({"path":name,"bytes":text.len(),
                "sha256":graphicle_memory::text::sha256(text.as_bytes())})
            })
            .collect();
        let begin = f
            .store
            .sync_prepare(
                &f.workspace,
                &f.key,
                &f.args(json!({"expected_snapshot":status["repository"]["snapshot"],"manifest":manifest})),
            )
            .unwrap();
        let uploaded: Vec<Value> = files
            .iter()
            .map(|(name, text)| json!({"path":name,"content":text}))
            .collect();
        f.store
            .sync_upload(
                &f.workspace,
                &f.key,
                &f.args(json!({"sync_id":begin["sync_id"],"files":uploaded})),
            )
            .unwrap();
        f.store
            .sync_commit(
                &f.workspace,
                &f.key,
                &f.args(json!({"sync_id":begin["sync_id"]})),
            )
            .unwrap();
        f
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repo);
        args
    }
    async fn run(&self, config: &model::Config, args: Value) -> Value {
        let queued = self
            .store
            .enqueue(&self.workspace, &self.key, &self.args(args), config)
            .unwrap();
        let worker = Worker::new(self.store.clone(), config.clone()).unwrap();
        for _ in 0..8 {
            worker.once().await.unwrap();
            let status = self
                .store
                .job_status(
                    &self.workspace,
                    &self.key,
                    &self.args(json!({"job_id":queued["id"]})),
                )
                .unwrap();
            if !["queued", "retry", "running"].contains(&s(&status, "state")) {
                return status;
            }
        }
        panic!("the job did not end");
    }
}

/// Answers with the first line of the first source it was sent that names the
/// deploy, as a model that quotes what it read.
fn quoting(body: &Value) -> Value {
    if let Some(texts) = body["input"]
        .as_array()
        .filter(|t| t.iter().all(Value::is_string))
    {
        return json!({"data":texts.iter().enumerate().map(|(i, _)| json!({"index":i,"embedding":[1.0, 2.0]})).collect::<Vec<_>>()});
    }
    let input: Value = serde_json::from_str(body["input"].as_str().unwrap()).unwrap();
    let wanted = if s(&input, "question").contains("region") {
        "region"
    } else {
        "password"
    };
    let evidence: Vec<Value> = input["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| {
            let line = s(source, "text").lines().find(|l| l.contains(wanted))?;
            Some(json!({"id":source["id"],"quote":line}))
        })
        .take(1)
        .collect();
    let answer = json!({"answer":"As quoted.","abstain":false,"evidence":evidence,"unresolved":[]});
    json!({"status":"completed","model":"m","usage":{"input_tokens":10,"output_tokens":5},
        "output":[{"type":"message","content":[{"type":"output_text","text":answer.to_string()}]}]})
}

/// From a stored file to the model and back: the file's credential is in no
/// request, a quote of the line that holds it is no verified quote, and a
/// quote of any other line is.
#[tokio::test]
async fn a_quote_that_holds_the_marker_is_never_a_verified_quote() {
    let (url, seen, task) = recorder(quoting).await;
    let password = "q8Zr42LmXw7Tn5Vb";
    let notes = format!(
        "# Deploy notes\n\nThe deploy region is eu-west-1 since May.\nThe deploy password: \"{password}\" is in the vault too.\n"
    );
    let project = Project::new(&[("notes.md", &notes)]);
    let config: model::Config = serde_json::from_value(json!({"default_model":"stub","embedding_model":"stub","models":{"stub":{
        "protocol":"responses","base_url":url,"model":"m","input_limit":16000,"output_limit":2000}}}))
    .unwrap();
    let asked = |question: &str| json!({"kind":"basic","question":question,"max_calls":1});
    let good = project
        .run(&config, asked("What is the deploy region?"))
        .await;
    assert_eq!(good["state"], "complete", "{good:#}");
    assert!(
        s(&good["result"]["evidence"][0], "quote").contains("eu-west-1"),
        "{good:#}"
    );
    let bad = project
        .run(&config, asked("What is the deploy password?"))
        .await;
    assert_ne!(bad["state"], "complete", "{bad:#}");
    assert!(!bad.to_string().contains("As quoted."), "{bad:#}");
    let embedded = project
        .run(&config, json!({"kind":"embed","max_calls":4}))
        .await;
    assert_eq!(embedded["state"], "complete", "{embedded:#}");
    let sent = seen.lock().unwrap();
    assert!(sent.len() >= 3);
    for (_, body) in sent.iter() {
        let text = body.to_string();
        assert!(!text.contains(password), "{text}");
        assert!(
            text.contains(REDACTED) && text.contains("eu-west-1"),
            "{text}"
        );
    }
    task.abort();
}

/// `fix` shows a model the marker in place of a file's credential. An edit that
/// would write the marker into the file is refused, with the reason, and
/// nothing of the round is written.
#[test]
fn an_edit_never_writes_the_marker_over_a_credential() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("app.py");
    let before = "PORT = 80\nPASSWORD = \"q8Zr42LmXw7T\"\n";
    std::fs::write(&file, before).unwrap();
    for reply in [
        json!({"edits":[{"path":"app.py","search":"PORT = 80\n",
            "replace":format!("PORT = 81\nPASSWORD = \"{REDACTED}\"\n")}]}),
        json!({"new_files":[{"path":"settings.py","content":format!("PASSWORD = \"{REDACTED}\"\n")}]}),
    ] {
        let problems = fix::apply(dir.path(), &reply).err().unwrap();
        assert!(problems[0].contains(REDACTED), "{problems:?}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        assert!(!dir.path().join("settings.py").exists());
    }
    fix::apply(
        dir.path(),
        &json!({"edits":[{"path":"app.py","search":"PORT = 80\n","replace":"PORT = 81\n"}]}),
    )
    .map_err(|problems| panic!("{problems:?}"))
    .ok();
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        before.replace("80", "81")
    );
}
