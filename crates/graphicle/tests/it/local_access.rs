//! Who may do what on a local server, and whose credentials it uses: a new
//! workspace takes the key of one that is owned here, a workspace's own
//! settings never name a variable of the server's environment, and the jobs a
//! sync queues for itself are not for callers.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use graphicle_runtime::{
    api::{self, App, router},
    local, model, settings,
    store::{Store, s},
    vault,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

/// A variable that every system sets, so no test has to change its own
/// environment.
const SET: &str = "PATH";

struct Fixture {
    _dir: TempDir,
    store: Store,
    workspace: String,
    owner: String,
    repository: String,
}
impl Fixture {
    fn new() -> Self {
        assert!(std::env::var(SET).is_ok_and(|value| !value.is_empty()));
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let created = store.create_workspace("Local access").unwrap();
        let (workspace, owner) = (s(&created, "id"), s(&created, "capability"));
        let project = store
            .register(
                workspace,
                owner,
                &json!({"project_key":"fixture","name":"Fixture"}),
            )
            .unwrap();
        Self {
            workspace: workspace.into(),
            owner: owner.into(),
            repository: s(&project, "id").into(),
            store,
            _dir: dir,
        }
    }
    fn app(&self, config: model::Config) -> App {
        App::new(self.store.clone(), config, vec!["localhost".into()]).unwrap()
    }
    fn reader(&self) -> String {
        let granted = self
            .store
            .grant(
                &self.workspace,
                &self.owner,
                &json!({"label":"Reader","role":"reader","repository_ids":[self.repository]}),
            )
            .unwrap();
        s(&granted, "capability").into()
    }
    /// The answer to `operation` for the owner.
    fn command(&self, operation: &str, mut args: Value) -> Result<Value, String> {
        args["repository_id"] = json!(self.repository);
        api::command(
            &self.app(model::Config::default()),
            &self.workspace,
            &self.owner,
            operation,
            &args,
        )
        .map_err(|error| error.message)
    }
}

async fn create(app: &Router, headers: &[(&str, &str)], body: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/workspaces")
        .header("host", "localhost")
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_new_workspace_takes_the_key_of_one_that_is_owned_here() {
    let f = Fixture::new();
    let mut app = f.app(model::Config::default());
    app.instance_secret = Some(Arc::new("the-data-folders-secret".into()));
    let local = router(app);
    let named = || json!({"name":"Second"});
    let owned = || json!({"name":"Second","owner_of":f.workspace});
    let key = |value: &str| [("x-workspace-capability", value.to_string())];
    let reader = f.reader();
    for (headers, body) in [
        (vec![], named()),
        (vec![], owned()),
        (key(&reader).to_vec(), owned()),
        (key("not-a-key").to_vec(), owned()),
        // The owner's key without its workspace, or with another one.
        (key(&f.owner).to_vec(), named()),
        (
            key(&f.owner).to_vec(),
            json!({"name":"Second","owner_of":"another"}),
        ),
        (
            vec![("x-graphicle-instance", "a-guess".to_string())],
            named(),
        ),
    ] {
        let headers: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
        let (status, answer) = create(&local, &headers, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?} {body}");
        assert!(answer.get("capability").is_none(), "{answer}");
        assert!(s(&answer, "error").contains("graphicle open"), "{answer}");
    }
    for (header, body) in [
        (("x-workspace-capability", f.owner.as_str()), owned()),
        (("x-graphicle-instance", "the-data-folders-secret"), named()),
    ] {
        let (status, created) = create(&local, &[header], body).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let opened = f
            .store
            .workspace(s(&created, "id"), s(&created, "capability"))
            .unwrap();
        assert_eq!(opened["credential_role"], "owner");
    }
    // A hosted server creates none this way, whoever asks.
    let hosted = router(
        f.app(model::Config::default())
            .hosted("https://memory.example.test")
            .unwrap(),
    );
    let (status, _) = create(&hosted, &[("x-workspace-capability", &f.owner)], owned()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[test]
fn a_workspaces_settings_never_name_a_variable_of_the_server() {
    let f = Fixture::new();
    let acl = json!({"workspace_readers":true,"credentials":[]});
    let provider = json!({"client_id":"fixture","client_secret_ref":SET,"pkce":false,
        "authorization_url":"https://sign-in.example.test/authorize",
        "token_url":"https://sign-in.example.test/token",
        "identity_url":"https://sign-in.example.test/user","scopes":["repo"]});
    for (operation, args) in [
        (
            "model.configure",
            json!({"name":"mine","profile":{"protocol":"chat","base_url":"https://models.example.test/v1",
                "model":"fixture","key_env":SET}}),
        ),
        (
            "connector.add",
            json!({"name":"Issues","kind":"jira","credential_env":SET,
                "config":{"base_url":"https://issues.example.test","jql":"project = A","acl":acl}}),
        ),
        (
            "connector.add",
            json!({"name":"Code","kind":"github","credential_ref":SET,
                "config":{"repository":"org/project","acl":acl}}),
        ),
        (
            "vector.configure",
            json!({"endpoint":"https://vectors.example.test","collection":"fixture","credential_ref":SET}),
        ),
        (
            "worker.configure",
            json!({"config":{"endpoint":"rediss://queue.example.test","namespace":"fixture","credential_ref":SET}}),
        ),
        (
            "graph.neo4j.configure",
            json!({"endpoint":"https://graph.example.test","credential_ref":SET}),
        ),
        (
            "oauth.configure",
            json!({"provider":"github","config":provider}),
        ),
        (
            "projection.retry",
            json!({"cleanup_id":"any","credential_ref":SET}),
        ),
    ] {
        let refused = f.command(operation, args).unwrap_err();
        assert_eq!(refused, vault::NOT_SAVED, "{operation}");
    }
    // Not told apart from a variable that is not set.
    for name in [SET, "GRAPHICLE_A_VARIABLE_THAT_IS_NOT_SET", ""] {
        let refused = f.store.resolve_credential(&f.workspace, name).unwrap_err();
        assert_eq!(refused.message, vault::NOT_SAVED, "{name}");
    }
}

/// A local model lies in a folder of the server. On one with a public address
/// its operator names the folders, in the configuration file.
#[test]
fn a_public_server_takes_a_models_folder_from_its_operator_only() {
    let f = Fixture::new();
    let folder = f._dir.path().join("model");
    let profile = json!({"protocol":"local_onnx","model":"small",
        "base_url":url::Url::from_directory_path(&folder).unwrap().to_string()});
    let refused = |operators: Option<model::Config>, hosted: bool| {
        let mut app = f.app(model::Config::default());
        if let Some(config) = operators {
            app.worker.config = Arc::new(config);
        }
        if hosted {
            app = app.hosted("https://memory.example.test").unwrap();
        }
        let args = json!({"name":"mine","profile":profile});
        api::command(&app, &f.workspace, &f.owner, "model.configure", &args)
            .unwrap_err()
            .message
            .contains("configuration file names")
    };
    assert!(refused(None, true));
    // The folder holds no model, so these are refused for that.
    assert!(!refused(None, false));
    let operators: model::Config =
        serde_json::from_value(json!({"models":{"small":profile}})).unwrap();
    assert!(!refused(Some(operators), true));
}

#[test]
fn a_profile_uses_a_variable_only_where_the_configuration_sends_it() {
    let f = Fixture::new();
    let profile = |base_url: &str, model: &str| json!({"protocol":"chat","base_url":base_url,"model":model,"key_env":SET});
    let theirs = "https://models.example.test/v1";
    let config: model::Config = serde_json::from_value(
        json!({"default_model":"theirs","models":{"theirs":profile(theirs, "large")}}),
    )
    .unwrap();
    // As an earlier version stored them.
    for (name, stored) in [
        (
            "elsewhere",
            profile("https://other.example.test/v1", "large"),
        ),
        ("theirs-smaller", profile(theirs, "small")),
    ] {
        f.store
            .connect()
            .unwrap()
            .execute(
                "INSERT INTO am_model_profiles VALUES(?,?,?,0,0)",
                graphicle_runtime::params![f.workspace, name, stored.to_string()],
            )
            .unwrap();
    }
    let effective = settings::configuration(&f.store, &f.workspace, &config).unwrap();
    let key = |name: &str| {
        settings::credential(&f.store, &f.workspace, &config, &effective.models[name])
            .map_err(|error| error.message)
    };
    let value = std::env::var(SET).unwrap();
    assert_eq!(key("theirs").unwrap().as_deref(), Some(value.as_str()));
    assert_eq!(
        key("theirs-smaller").unwrap().as_deref(),
        Some(value.as_str())
    );
    assert_eq!(key("elsewhere").unwrap_err(), vault::NOT_SAVED);
    let status = settings::status(&f.store, &f.workspace, &f.owner, &config).unwrap();
    for model in status["models"].as_array().unwrap() {
        assert_eq!(
            model["credentials_available"],
            model["name"] != "elsewhere",
            "{model}"
        );
    }
}

#[test]
fn the_jobs_of_a_sync_are_not_for_callers() {
    let f = Fixture::new();
    let config: model::Config = serde_json::from_value(json!({"default_model":"m","models":{
        "m":{"protocol":"chat","base_url":"http://127.0.0.1:1/v1","model":"fixture"}}}))
    .unwrap();
    for key in [f.reader(), f.owner.clone()] {
        for kind in ["project", "link"] {
            let refused = f
                .store
                .enqueue(
                    &f.workspace,
                    &key,
                    &json!({"repository_id":f.repository,"kind":kind,"episode":"any","labels":["main"]}),
                    &config,
                )
                .unwrap_err();
            assert!(refused.message.contains("queued by a sync"), "{refused}");
        }
    }
    let jobs = f
        .store
        .job_status(
            &f.workspace,
            &f.owner,
            &json!({"repository_id":f.repository}),
        )
        .unwrap();
    assert_eq!(jobs["jobs"].as_array().map(Vec::len), Some(0), "{jobs}");
}

/// A new owner key takes the old one's place everywhere: the old key opens
/// nothing, what it queued is cancelled, the service's own work and the
/// members' keys go on, and the data folder signs in with the new one.
#[test]
fn a_renewed_owner_key_replaces_the_old_one() {
    let f = Fixture::new();
    let old = local::Session {
        workspace: f.workspace.clone(),
        capability: f.owner.clone(),
        project: Some(f.repository.clone()),
    };
    local::save_session(&f.store, &old).unwrap();
    let reader = f.reader();
    let config: model::Config = serde_json::from_value(json!({"default_model":"m","models":{
        "m":{"protocol":"chat","base_url":"http://127.0.0.1:1/v1","model":"fixture"}}}))
    .unwrap();
    f.store
        .enqueue(
            &f.workspace,
            &f.owner,
            &json!({"repository_id":f.repository,"kind":"basic","question":"Who?"}),
            &config,
        )
        .unwrap();
    f.store
        .graph_project(&f.workspace, &f.owner, &f.repository)
        .unwrap();
    // A sign-in to a connector that waits for its answer, and what it keeps
    // sealed until then.
    let verifier = f
        .store
        .save_secret(&f.workspace, "oauth-verifier:state", "sealed")
        .unwrap();
    let hash = |key: &str| graphicle_memory::text::sha256(key.as_bytes());
    f.store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO am_oauth_pending VALUES('state',?,?,'mail','http://127.0.0.1/',?,'9999',0)",
            graphicle_runtime::params![f.workspace, hash(&f.owner), verifier],
        )
        .unwrap();
    let sign_ins = || -> [i64; 2] {
        ["am_oauth_pending", "am_secrets"].map(|table| {
            let count = format!("SELECT count(*) FROM {table}");
            let db = f.store.connect().unwrap();
            db.query_row(&count, [], |row| row.get(0)).unwrap()
        })
    };
    // A member's session cannot do it, and a key that cannot be kept is not
    // made.
    let member = local::Session {
        capability: reader.clone(),
        ..old.clone()
    };
    assert!(local::renew_owner_key(&f.store, &member).is_err());
    let failed = f
        .store
        .renew_owner_key(&f.workspace, &f.owner, |_| {
            Err(graphicle_runtime::Error::bad("no room"))
        })
        .unwrap_err();
    assert_eq!(failed.message, "no room");
    f.store.workspace(&f.workspace, &f.owner).unwrap();
    assert_eq!(sign_ins(), [1, 1]);

    let renewed = local::renew_owner_key(&f.store, &old).unwrap();
    assert_eq!(sign_ins(), [0, 0]);
    assert_eq!(renewed["cancelled_jobs"], 1, "{renewed}");
    assert_eq!(renewed["other_keys"][0]["label"], "Reader", "{renewed}");
    assert_eq!(renewed["other_keys"].as_array().unwrap().len(), 1);
    assert!(!renewed.to_string().contains(&reader), "{renewed}");
    assert!(renewed.get("capability").is_none(), "{renewed}");
    assert!(f.store.workspace(&f.workspace, &f.owner).is_err());
    let now = local::session(&f.store, false).unwrap();
    assert_ne!(now.capability, f.owner);
    assert_eq!(now.project, old.project);
    assert_eq!(
        f.store.workspace(&now.workspace, &now.capability).unwrap()["credential_role"],
        "owner"
    );
    assert_eq!(
        f.store.workspace(&f.workspace, &reader).unwrap()["credential_role"],
        "reader"
    );
    let jobs = |key: &str, state: &str| -> i64 {
        f.store
            .connect()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM am_jobs WHERE principal_hash=? AND state=?",
                graphicle_runtime::params![hash(key), state],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(jobs(&now.capability, "cancelled"), 1);
    for state in ["queued", "retry", "running", "cancelled"] {
        assert_eq!(jobs(&f.owner, state), 0, "{state}");
    }

    // Stopped after the store had the next key, before the session file did.
    let waiting = f.store.directory.join("local-session.next.json");
    f.store
        .renew_owner_key(&now.workspace, &now.capability, |key| {
            let next = local::Session {
                capability: key.into(),
                ..now.clone()
            };
            local::write_private(&waiting, &serde_json::to_vec(&next).unwrap())
        })
        .unwrap();
    let recovered = local::session(&f.store, false).unwrap();
    assert_ne!(recovered.capability, now.capability);
    assert!(!waiting.exists());
    let again = local::session(&f.store, false).unwrap();
    assert_eq!(again.capability, recovered.capability);
}
