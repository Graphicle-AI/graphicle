use axum::{
    body::{Body, to_bytes},
    http::{Request, header},
};
use graphicle_runtime::{
    api::{self, App},
    db, distributed, fix, local, local_inference, model, oauth, settings,
    store::{Store, s},
    terminal, vault,
};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use tower::ServiceExt;

#[test]
fn resolve_credential_rejects_bare_env_vars_and_accepts_vault_secrets() {
    let _hosted_guard = HOSTED_TEST_LOCK.blocking_lock();
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Vault").unwrap();
    let workspace = s(&ws, "id");

    // PATH is always set and non-empty in the test environment; bare env-var
    // names must be rejected rather than exfiltrating host environment vars.
    assert!(std::env::var_os("PATH").is_some());
    let err = store.resolve_credential(workspace, "PATH").unwrap_err();
    assert_eq!(err.message, vault::NOT_SAVED, "{}", err.message);
    let err = store
        .resolve_credential(workspace, "GRAPHICLE_DATABASE_URL")
        .unwrap_err();
    assert_eq!(err.message, vault::NOT_SAVED, "{}", err.message);

    let secret_id = store
        .save_secret(workspace, "api-key", "sk-vault-secret-12345")
        .unwrap();
    assert_eq!(
        store
            .resolve_credential(workspace, &format!("secret:{secret_id}"))
            .unwrap(),
        "sk-vault-secret-12345"
    );
}

#[test]
fn db_profiles_strip_bare_env_keys_while_preserving_vault_and_operator_base_keys() {
    let _hosted_guard = HOSTED_TEST_LOCK.blocking_lock();
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Settings").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let secret_id = store
        .save_secret(&workspace, "stored", "sk-stored-secret-987654")
        .unwrap();

    // Seed both a !operators_own raw bare-env DB profile (with tokenizer path)
    // and a vault-backed DB profile.
    let raw_db_profile = json!({
        "protocol": "responses",
        "base_url": "https://raw-db.example.com/v1",
        "model": "raw-db",
        "key_env": "PATH",
        "tokenizer": "/etc/passwd",
        "input_limit": 16000,
        "output_limit": 2048
    });
    let vault_db_profile = json!({
        "protocol": "responses",
        "base_url": "https://api.example.com/v1",
        "model": "vault-db",
        "key_env": format!("secret:{secret_id}"),
        "input_limit": 16000,
        "output_limit": 2048
    });
    let db = store.connect().unwrap();
    db.execute(
        "INSERT INTO am_model_profiles VALUES(?,?,?,0,0)",
        graphicle_runtime::params![workspace, "raw_db", raw_db_profile.to_string()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO am_model_profiles VALUES(?,?,?,0,0)",
        graphicle_runtime::params![workspace, "vault_db", vault_db_profile.to_string()],
    )
    .unwrap();

    let base: model::Config = serde_json::from_value(json!({
        "default_model": "base_set",
        "models": {
            "base_set": {
                "protocol": "responses",
                "base_url": "https://api.example.com/v1",
                "model": "base-1",
                "key_env": "PATH"
            },
            "base_unset": {
                "protocol": "responses",
                "base_url": "https://api.example.com/v1",
                "model": "base-2",
                "key_env": "GRAPHICLE_TEST_NONEXISTENT_KEY_987654"
            }
        }
    }))
    .unwrap();

    // `settings::configuration` strips `tokenizer` from DB rows while
    // `settings::credential` rejects `!operators_own` bare env keys with `vault::NOT_SAVED`.
    let cfg = settings::configuration(&store, &workspace, &base).unwrap();
    assert_eq!(cfg.models["raw_db"].tokenizer, None);
    let raw_err =
        settings::credential(&store, &workspace, &base, &cfg.models["raw_db"]).unwrap_err();
    assert_eq!(raw_err.message, vault::NOT_SAVED);
    assert_eq!(
        cfg.models["vault_db"].key_env.as_deref(),
        Some(format!("secret:{secret_id}").as_str())
    );
    assert_eq!(
        settings::credential(&store, &workspace, &base, &cfg.models["vault_db"])
            .unwrap()
            .as_deref(),
        Some("sk-stored-secret-987654")
    );
    assert_eq!(cfg.models["base_set"].key_env.as_deref(), Some("PATH"));
    assert!(
        settings::credential(&store, &workspace, &base, &cfg.models["base_set"])
            .unwrap()
            .is_some()
    );
    assert_eq!(
        cfg.models["base_unset"].key_env.as_deref(),
        Some("GRAPHICLE_TEST_NONEXISTENT_KEY_987654")
    );

    // `settings::scrub_configuration` retains DB bare env `key_env` and tokenizer for `fix::Scrub::of`.
    let scrub_cfg = settings::scrub_configuration(&store, &workspace, &base).unwrap();
    assert_eq!(scrub_cfg.models["raw_db"].key_env.as_deref(), Some("PATH"));
    assert_eq!(
        scrub_cfg.models["raw_db"].tokenizer.as_deref(),
        Some("/etc/passwd")
    );
    let scrub = fix::Scrub::of(&scrub_cfg);
    assert!(scrub.remove.iter().any(|name| name == "PATH"));

    // `settings::status` reports `credentials_available == false` for `!operators_own` DB profiles.
    let status = settings::status(&store, &workspace, &owner, &base).unwrap();
    let models = status["models"].as_array().unwrap();
    let avail = |name: &str| {
        models.iter().find(|m| m["name"] == name).unwrap()["credentials_available"]
            .as_bool()
            .unwrap()
    };
    assert!(avail("vault_db"));
    assert!(avail("base_set"));
    assert!(!avail("base_unset"));
    assert!(!avail("raw_db")); // !operators_own bare env rejected with NOT_SAVED

    // `terminal::model_state` evaluates `base` bare env vars and `secret:` refs.
    let session = local::Session {
        workspace: workspace.clone(),
        capability: owner.clone(),
        project: None,
    };
    let state_set = terminal::model_state(Some((&store, &session)), &base).unwrap();
    assert!(state_set.key_available);

    let mut base_unset = base.clone();
    base_unset.default_model = Some("base_unset".into());
    let state_unset = terminal::model_state(Some((&store, &session)), &base_unset).unwrap();
    assert!(!state_unset.key_available);

    let mut base_vault = base.clone();
    base_vault.default_model = Some("vault_db".into());
    let state_vault = terminal::model_state(Some((&store, &session)), &base_vault).unwrap();
    assert!(state_vault.key_available);
}

#[tokio::test]
async fn body_limits_cap_pre_auth_and_control_routes_while_allowing_large_commands() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Limits").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let project = store
        .register(
            &workspace,
            &owner,
            &json!({"project_key": "lim", "name": "Limits"}),
        )
        .unwrap();
    let repository = s(&project, "id").to_string();

    let router = api::router(
        App::new(
            store.clone(),
            model::Config::default(),
            vec!["localhost".into()],
        )
        .unwrap(),
    );

    // Pre-auth /api/workspaces capped at 64 KiB.
    let req = Request::builder()
        .method("POST")
        .uri("/api/workspaces")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name": "x".repeat(128 * 1024)}).to_string(),
        ))
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 413);

    // Pre-auth /api/local-session capped at 64 KiB.
    let req = Request::builder()
        .method("POST")
        .uri("/api/local-session")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"ticket": "x".repeat(128 * 1024)}).to_string(),
        ))
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 413);

    // Control route /v1/workspaces/{ws}/budget capped at 64 KiB.
    let req = Request::builder()
        .method("POST")
        .uri(format!("/v1/workspaces/{workspace}/budget"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"monthly_requests": 100, "pad": "x".repeat(128 * 1024)}).to_string(),
        ))
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 413);

    // Command routes accept > 24 MiB payloads (aligned with REQUEST_BYTES / document_bytes).
    let large_body = json!({
        "operation": "status",
        "arguments": {"repository_id": repository, "pad": "x".repeat(26 * 1024 * 1024)}
    })
    .to_string();
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/workspaces/{workspace}/repositories/command"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from(large_body))
        .unwrap();
    let status = router.clone().oneshot(req).await.unwrap().status().as_u16();
    assert_ne!(status, 413, "command route rejected 26 MiB body with 413");

    let v1_body = json!({
        "operation": "status",
        "arguments": {"pad": "x".repeat(26 * 1024 * 1024)}
    })
    .to_string();
    let req = Request::builder()
        .method("POST")
        .uri(format!(
            "/v1/workspaces/{workspace}/repos/{repository}/commands"
        ))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from(v1_body))
        .unwrap();
    let status = router.oneshot(req).await.unwrap().status().as_u16();
    assert_ne!(
        status, 413,
        "v1 commands route rejected 26 MiB body with 413"
    );
}

#[test]
fn cached_mcp_tools_list_and_validate_arguments() {
    let _hosted_guard = HOSTED_TEST_LOCK.blocking_lock();
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("MCP").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let project = store
        .register(
            &workspace,
            &owner,
            &json!({"project_key": "mcp", "name": "MCP"}),
        )
        .unwrap();
    let repository = s(&project, "id").to_string();
    let app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();

    let list = api::mcp(
        &app,
        &workspace,
        &owner,
        &repository,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
    )
    .unwrap();
    assert!(
        list["result"]["tools"]
            .as_array()
            .is_some_and(|t| !t.is_empty())
    );

    let valid = api::mcp(
        &app,
        &workspace,
        &owner,
        &repository,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "repository_status", "arguments": {}}
        }),
    )
    .unwrap();
    assert_eq!(valid["result"]["isError"], false, "{valid}");

    let invalid = api::mcp(
        &app,
        &workspace,
        &owner,
        &repository,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "repository_status", "arguments": {"unexpected": 1}}
        }),
    )
    .unwrap();
    assert!(
        invalid["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("published contract")),
        "{invalid}"
    );
}

#[test]
fn product_meter_authenticates_without_writing_under_read_only() {
    let _hosted_guard = HOSTED_TEST_LOCK.blocking_lock();
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    const CHILD: &str = "GRAPHICLE_R2_RO_METER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "product_meter_authenticates_without_writing_under_read_only",
                "--exact",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("GRAPHICLE_READ_ONLY")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "stdout={stdout}\nstderr={stderr}"
        );
        return;
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let dir = TempDir::new().unwrap();
        let data = dir.path().join("data");
        let store = Store::open(&data).unwrap();
        let ws = store.create_workspace("RO Meter").unwrap();
        let workspace = s(&ws, "id").to_string();
        let owner = s(&ws, "capability").to_string();
        let project = store
            .register(
                &workspace,
                &owner,
                &json!({"project_key": "rom", "name": "RO Meter"}),
            )
            .unwrap();
        let repository = s(&project, "id").to_string();
        let before_usage: i64 = store
            .read(|db| {
                Ok(db.query_row(
                    "SELECT count(*) FROM am_usage WHERE workspace_id=?",
                    [&workspace],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(before_usage, 0);
        assert!(terminal::note_data_version(&data).is_none());
        drop(store);

        db::set_read_only(true);
        let ro_store = Store::open(&data).unwrap();
        let router = api::router(
            App::new(
                ro_store.clone(),
                model::Config::default(),
                vec!["localhost".into()],
            )
            .unwrap(),
        );

        // Non-exempt operation (`files`) goes through `product::meter`,
        // authenticating via `authorized_read` without writing `am_usage`.
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/workspaces/{workspace}/repositories/command"))
            .header("host", "localhost")
            .header("authorization", format!("Bearer {owner}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"operation": "files", "arguments": {"repository_id": repository}})
                    .to_string(),
            ))
            .unwrap();
        let response = router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        assert!(
            response
                .headers()
                .get("x-graphicle-requests-remaining")
                .is_none()
        );

        // Bad capability is denied cleanly.
        let req = Request::builder()
            .method("POST")
            .uri(format!("/api/workspaces/{workspace}/repositories/command"))
            .header("host", "localhost")
            .header("authorization", "Bearer invalid-token")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"operation": "files", "arguments": {"repository_id": repository}})
                    .to_string(),
            ))
            .unwrap();
        let denied = router.oneshot(req).await.unwrap();
        assert_eq!(denied.status(), 403);

        let after_usage: i64 = ro_store
            .read(|db| {
                Ok(db.query_row(
                    "SELECT count(*) FROM am_usage WHERE workspace_id=?",
                    [&workspace],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(after_usage, 0);
        db::set_read_only(false);
    });
}

#[tokio::test]
async fn m3a_local_session_map_cookie_logout_and_no_raw_capability_in_json() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws1 = store.create_workspace("W1").unwrap();
    let ws2 = store.create_workspace("W2").unwrap();
    let w1 = s(&ws1, "id").to_string();
    let c1 = s(&ws1, "capability").to_string();
    let w2 = s(&ws2, "id").to_string();
    let c2 = s(&ws2, "capability").to_string();
    let app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();

    // Per-workspace cap (8) isolates workspaces cleanly.
    let mut tickets = Vec::new();
    for _ in 0..8 {
        tickets.push(
            app.browser_ticket(json!({"workspace": w1, "capability": c1, "project": null}))
                .unwrap(),
        );
    }
    assert!(
        app.browser_ticket(json!({"workspace": w1, "capability": c1, "project": null}))
            .is_err()
    );
    let t2 = app
        .browser_ticket(json!({"workspace": w2, "capability": c2, "project": null}))
        .unwrap();

    let router = api::router(app.clone());
    let req = Request::builder()
        .method("POST")
        .uri("/api/local-session")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(json!({"ticket": tickets[0]}).to_string()))
        .unwrap();
    let resp = router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("graphicle_session="), "{set_cookie}");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
    assert!(set_cookie.contains("Max-Age=43200"), "{set_cookie}");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["workspace"], w1);
    assert!(body.get("capability").is_none(), "{body}");

    // Replay rejected, other workspace ticket still valid.
    let replay = Request::builder()
        .method("POST")
        .uri("/api/local-session")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(json!({"ticket": tickets[0]}).to_string()))
        .unwrap();
    assert_eq!(router.clone().oneshot(replay).await.unwrap().status(), 403);

    // Logout requires X-Graphicle-Request: 1 and clears cookie.
    let bad_logout = Request::builder()
        .method("POST")
        .uri("/api/local-session/logout")
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(bad_logout).await.unwrap().status(),
        403
    );

    let good_logout = Request::builder()
        .method("POST")
        .uri("/api/local-session/logout")
        .header("host", "localhost")
        .header("x-graphicle-request", "1")
        .body(Body::empty())
        .unwrap();
    let logout_resp = router.clone().oneshot(good_logout).await.unwrap();
    assert_eq!(logout_resp.status(), 200);
    let clear_cookie = logout_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(clear_cookie.contains("Max-Age=0"), "{clear_cookie}");

    // Hosted cookie uses __Host- prefix and Secure.
    let hosted_app = app.hosted("https://app.example").unwrap();
    let hosted_router = api::router(hosted_app);
    let req2 = Request::builder()
        .method("POST")
        .uri("/api/local-session")
        .header("host", "app.example")
        .header("content-type", "application/json")
        .body(Body::from(json!({"ticket": t2}).to_string()))
        .unwrap();
    let hosted_resp = hosted_router.oneshot(req2).await.unwrap();
    assert_eq!(hosted_resp.status(), 200);
    let hosted_cookie = hosted_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        hosted_cookie.starts_with("__Host-graphicle_session="),
        "{hosted_cookie}"
    );
    assert!(hosted_cookie.contains("; Secure"), "{hosted_cookie}");
}

/// The browser's cookie holds a random number that only this server can read,
/// under a name that no server on another port of this computer uses; it is
/// good for nothing after the sign-out.
#[tokio::test]
async fn a_browser_session_is_a_random_number_that_ends_with_the_sign_out() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Session").unwrap();
    let w = s(&ws, "id").to_string();
    let cap = s(&ws, "capability").to_string();
    let mut app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();
    app.address = Some("127.0.0.1:7421".parse().unwrap());
    let router = api::router(app.clone());
    let sign_in = |held: String| {
        let ticket = app
            .browser_ticket(json!({"workspace": w, "capability": cap, "project": null}))
            .unwrap();
        let request = Request::builder()
            .method("POST")
            .uri("/api/local-session")
            .header("host", "localhost")
            .header("content-type", "application/json")
            .header("x-graphicle-request", "1")
            .header("cookie", held)
            .body(Body::from(json!({"ticket": ticket}).to_string()))
            .unwrap();
        let router = router.clone();
        async move {
            let reply = router.oneshot(request).await.unwrap();
            assert_eq!(reply.status(), 200);
            let set = reply.headers()[header::SET_COOKIE].to_str().unwrap();
            set.split(';').next().unwrap().to_owned()
        }
    };
    let read = |held: String| {
        let request = Request::builder()
            .method("GET")
            .uri(format!("/api/workspaces/{w}"))
            .header("host", "localhost")
            .header("cookie", held)
            .body(Body::empty())
            .unwrap();
        let router = router.clone();
        async move { router.oneshot(request).await.unwrap().status() }
    };

    let first = sign_in("other=1".into()).await;
    let number = first.strip_prefix("graphicle_session_7421=").unwrap();
    assert_eq!(number.len(), 43, "{first}");
    assert!(!first.contains(&cap));
    assert_eq!(read(first.clone()).await, 200);
    // A change needs the header that only the server's own pages send.
    for (sent, status) in [(false, 403), (true, 200)] {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/api/workspaces/{w}/browser-session"))
            .header("host", "localhost")
            .header("cookie", first.clone())
            .header("content-type", "application/json");
        if sent {
            request = request.header("x-graphicle-request", "1");
        }
        let request = request.body(Body::from("{}")).unwrap();
        let reply = router.clone().oneshot(request).await.unwrap();
        assert_eq!(reply.status(), status);
    }
    // A number this server did not give, and a session cookie of a server on
    // another port, open nothing.
    let unknown = format!("graphicle_session_7421={}", "A".repeat(43));
    assert_eq!(read(unknown).await, 403);
    assert_eq!(
        read(first.replace("_7421=", "_7422=")).await,
        403,
        "another port's cookie"
    );
    // The sign-in of an extension keeps working beside a number of before.
    let both = format!(
        "graphicle_session_7421={}; graphicle_session={cap}",
        "A".repeat(43)
    );
    assert_eq!(read(both).await, 200);

    // A second sign-in of the same browser ends its first session.
    let second = sign_in(first.clone()).await;
    assert_ne!(first, second);
    assert_eq!(read(first).await, 403);
    assert_eq!(read(second.clone()).await, 200);
    let sign_out = Request::builder()
        .method("POST")
        .uri("/api/local-session/logout")
        .header("host", "localhost")
        .header("cookie", second.clone())
        .header("x-graphicle-request", "1")
        .body(Body::empty())
        .unwrap();
    let reply = router.clone().oneshot(sign_out).await.unwrap();
    assert_eq!(reply.status(), 200);
    let cleared: Vec<_> = reply
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect();
    assert_eq!(cleared, ["graphicle_session_7421=", "graphicle_session="]);
    assert_eq!(read(second).await, 403);
}

#[tokio::test]
async fn m3a_boundary_cookie_explicit_auth_host_case_and_hosted_models() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Boundary").unwrap();
    let w = s(&ws, "id").to_string();
    let cap = s(&ws, "capability").to_string();
    let app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();
    let router = api::router(app.clone());

    // OWS cookie + case-insensitive Host allowed.
    let req = Request::builder()
        .method("GET")
        .uri(format!("/api/workspaces/{w}"))
        .header("host", "LocalHost")
        .header("cookie", format!("graphicle_session = \t{cap}\t "))
        .body(Body::empty())
        .unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), 200);

    // Empty `Bearer ` must NOT count as explicit auth to skip cookie CSRF check.
    let empty_bearer = Request::builder()
        .method("POST")
        .uri(format!("/api/workspaces/{w}/browser-session"))
        .header("host", "localhost")
        .header("authorization", "Bearer ")
        .header("cookie", format!("graphicle_session={cap}"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(empty_bearer).await.unwrap().status(),
        403
    );

    // Valid-shape bad explicit Bearer MUST NOT fall back to session cookie.
    let bad_bearer_with_cookie = Request::builder()
        .method("POST")
        .uri(format!("/api/workspaces/{w}/browser-session"))
        .header("host", "localhost")
        .header("authorization", "Bearer wrong-cap")
        .header("cookie", format!("graphicle_session={cap}"))
        .header("x-graphicle-request", "1")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        router
            .clone()
            .oneshot(bad_bearer_with_cookie)
            .await
            .unwrap()
            .status(),
        403
    );

    // Hosted GET /api/models requires authentication and omits credentials_available.
    let hosted_router = api::router(app.hosted("https://app.example").unwrap());
    let unauth_models = Request::builder()
        .method("GET")
        .uri("/api/models")
        .header("host", "app.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        hosted_router
            .clone()
            .oneshot(unauth_models)
            .await
            .unwrap()
            .status(),
        403
    );
    let auth_models = Request::builder()
        .method("GET")
        .uri("/api/models")
        .header("host", "app.example")
        .header("authorization", format!("Bearer {cap}"))
        .body(Body::empty())
        .unwrap();
    let models_resp = hosted_router.oneshot(auth_models).await.unwrap();
    assert_eq!(models_resp.status(), 200);
}

#[tokio::test]
async fn m3a_oauth_initiator_cookie_binding_and_db_storage() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("OAuth").unwrap();
    let w = s(&ws, "id").to_string();
    let cap = s(&ws, "capability").to_string();

    let sec = store
        .put_credential(
            &w,
            &cap,
            &json!({"name": "gh-client-secret", "value": "dummy-gh-secret"}),
        )
        .unwrap();
    oauth::configure(
        &store,
        &w,
        &cap,
        &json!({
            "provider": "github",
            "config": {
                "client_id": "cid-1",
                "client_secret_ref": sec["credential_ref"],
                "authorization_url": "https://github.com/login/oauth/authorize",
                "token_url": "https://github.com/login/oauth/access_token",
                "identity_url": "https://api.github.com/user",
                "scopes": ["read:user"],
                "pkce": true
            }
        }),
    )
    .unwrap();
    // OAuth provider config is persisted in encrypted DB storage, not plaintext disk file.
    assert!(!dir.path().join(format!("oauth-{w}.json")).exists());
    let creds = store.list_credentials(&w, &cap).unwrap();
    assert_eq!(creds.as_array().unwrap().len(), 1);

    let app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();
    let router = api::router(app);
    let start_req = Request::builder()
        .method("POST")
        .uri(format!("/api/workspaces/{w}/oauth/start"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {cap}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"provider": "github"}).to_string()))
        .unwrap();
    let start_resp = router.clone().oneshot(start_req).await.unwrap();
    assert_eq!(start_resp.status(), 200);
    let cookie_header = start_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        cookie_header.starts_with("graphicle_oauth="),
        "{cookie_header}"
    );
    assert!(cookie_header.contains("HttpOnly"), "{cookie_header}");
    let nonce_cookie = cookie_header.split(';').next().unwrap().to_string();
    let start_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(start_resp.into_body(), 8192).await.unwrap()).unwrap();
    let auth_url = url::Url::parse(start_json["authorization_url"].as_str().unwrap()).unwrap();
    let state_param = auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();

    // Missing or mismatched initiator cookie is rejected before burning pending state.
    let no_cookie_cb = Request::builder()
        .method("GET")
        .uri(format!(
            "/oauth/callback/github?state={state_param}&code=abc"
        ))
        .header("host", "localhost")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.clone().oneshot(no_cookie_cb).await.unwrap().status(),
        403
    );

    let wrong_cookie_cb = Request::builder()
        .method("GET")
        .uri(format!(
            "/oauth/callback/github?state={state_param}&code=abc"
        ))
        .header("host", "localhost")
        .header("cookie", "graphicle_oauth=wrong-nonce")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router
            .clone()
            .oneshot(wrong_cookie_cb)
            .await
            .unwrap()
            .status(),
        403
    );

    // Matching cookie passes initiator check (then fails reaching external github.com in offline test, not 403).
    let good_cookie_cb = Request::builder()
        .method("GET")
        .uri(format!(
            "/oauth/callback/github?state={state_param}&code=abc"
        ))
        .header("host", "localhost")
        .header("cookie", nonce_cookie)
        .body(Body::empty())
        .unwrap();
    let good_status = router
        .oneshot(good_cookie_cb)
        .await
        .unwrap()
        .status()
        .as_u16();
    assert_ne!(good_status, 403);
}

#[tokio::test]
async fn m3a_product_namespace_exemptions_and_repo_commands_admin_block() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Product").unwrap();
    let w = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let project = store
        .register(&w, &owner, &json!({"project_key": "p", "name": "P"}))
        .unwrap();
    let r = s(&project, "id").to_string();
    let app = App::new(store, model::Config::default(), vec!["localhost".into()]).unwrap();
    let router = api::router(app);

    // Exhaust monthly request budget to 0.
    let budget_req = Request::builder()
        .method("POST")
        .uri(format!("/v1/workspaces/{w}/budget"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"monthly_requests": 0}).to_string()))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(budget_req).await.unwrap().status(),
        200
    );

    // Namespace export and delete remain exempt from request metering.
    let export_req = Request::builder()
        .method("GET")
        .uri(format!(
            "/api/workspaces/{w}/memory-namespaces/team-a/export"
        ))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .body(Body::empty())
        .unwrap();
    assert_ne!(
        router.clone().oneshot(export_req).await.unwrap().status(),
        429
    );
    let delete_req = Request::builder()
        .method("POST")
        .uri(format!(
            "/api/workspaces/{w}/memory-namespaces/team-a/delete"
        ))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_ne!(
        router.clone().oneshot(delete_req).await.unwrap().status(),
        429
    );

    // Reset budget and verify workspace-admin ops are blocked on repo-scoped /v1 commands.
    let uncap_req = Request::builder()
        .method("POST")
        .uri(format!("/v1/workspaces/{w}/budget"))
        .header("host", "localhost")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"monthly_requests": 100}).to_string()))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(uncap_req).await.unwrap().status(),
        200
    );

    for op in [
        "credential.store",
        "workspace.members",
        "model.configure",
        "oauth.configure",
        "worker.configure",
        "register",
    ] {
        let cmd = Request::builder()
            .method("POST")
            .uri(format!("/v1/workspaces/{w}/repos/{r}/commands"))
            .header("host", "localhost")
            .header("authorization", format!("Bearer {owner}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"operation": op, "arguments": {}}).to_string(),
            ))
            .unwrap();
        assert_eq!(
            router.clone().oneshot(cmd).await.unwrap().status(),
            400,
            "expected 400 blocking {op}"
        );
    }
}

#[test]
fn m3a_vault_settings_distributed_ssrf_and_handoff_hardening() {
    let _hosted_guard = HOSTED_TEST_LOCK.blocking_lock();
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws1 = store.create_workspace("VaultCap").unwrap();
    let w1 = s(&ws1, "id").to_string();
    let c1 = s(&ws1, "capability").to_string();
    let ws2 = store.create_workspace("Queue2").unwrap();
    let w2 = s(&ws2, "id").to_string();
    let c2 = s(&ws2, "capability").to_string();
    let p1 = store
        .register(&w1, &c1, &json!({"project_key": "r1", "name": "R1"}))
        .unwrap();
    let p2 = store
        .register(&w2, &c2, &json!({"project_key": "r2", "name": "R2"}))
        .unwrap();

    // Vault rejects reserved oauth-verifier:/oauth-config: prefixes.
    assert!(
        store
            .put_credential(&w1, &c1, &json!({"name": "oauth-verifier:x", "value": "v"}))
            .is_err()
    );
    assert!(
        store
            .put_credential(
                &w1,
                &c1,
                &json!({"name": "oauth-config:github", "value": "v"})
            )
            .is_err()
    );

    // Distributed queue namespace collision across workspaces is rejected.
    let q1_cred = store
        .put_credential(&w1, &c1, &json!({"name": "redis1", "value": "pw1"}))
        .unwrap();
    let q2_cred = store
        .put_credential(&w2, &c2, &json!({"name": "redis2", "value": "pw2"}))
        .unwrap();
    distributed::configure(
        &store,
        &w1,
        &c1,
        &json!({
            "repository_id": s(&p1, "id"),
            "config": {
                "endpoint": "redis://127.0.0.1:6379/0",
                "namespace": "shared_ns",
                "credential_ref": q1_cred["credential_ref"]
            }
        }),
    )
    .unwrap();
    assert!(
        distributed::configure(
            &store,
            &w2,
            &c2,
            &json!({
                "repository_id": s(&p2, "id"),
                "config": {
                    "endpoint": "redis://127.0.0.1:6379/0",
                    "namespace": "SHARED_NS",
                    "credential_ref": q2_cred["credential_ref"]
                }
            }),
        )
        .is_err()
    );

    // Settings rejects tokenizer paths and hosted SSRF targets.
    assert!(
        settings::configure(
            &store,
            &w1,
            &c1,
            &model::Config::default(),
            &json!({
                "name": "bad-tok",
                "profile": {
                    "protocol": "chat",
                    "base_url": "https://api.example.com/v1",
                    "model": "m",
                    "tokenizer": "/etc/passwd"
                }
            }),
        )
        .is_err()
    );
    assert!(
        settings::configure_with_hosted(
            &store,
            &w1,
            &c1,
            &model::Config::default(),
            &json!({
                "name": "ssrf",
                "profile": {
                    "protocol": "chat",
                    "base_url": "https://169.254.169.254/v1",
                    "model": "m"
                }
            }),
            true,
        )
        .is_err()
    );

    // Hosted outbound URL checks block loopback, RFC1918, CGNAT, and link-local.
    for blocked in [
        "http://127.0.0.1:11434/v1",
        "https://localhost/v1",
        "https://10.0.0.1/v1",
        "https://192.168.1.5/v1",
        "https://100.64.0.1/v1",
        "https://[::1]/v1",
    ] {
        assert!(
            model::checked_url_for(blocked, true).is_err(),
            "expected hosted SSRF refusal: {blocked}"
        );
    }

    // Browser handoff writes 0600 file inside 0700 dir without leaking ticket in file:// URI.
    let (file_path, file_url) = local::prepare_browser_handoff(
        dir.path(),
        "http://127.0.0.1:8080/#session=ticket-xyz</script><script>alert(1)</script>",
    )
    .unwrap();
    assert!(!file_url.contains("ticket-xyz"), "{file_url}");
    assert!(file_url.starts_with("file://"), "{file_url}");
    let html = std::fs::read_to_string(&file_path).unwrap();
    assert!(html.contains("ticket-xyz"));
    assert!(
        html.contains(
            "ticket-xyz\\u003c/script\\u003e\\u003cscript\\u003ealert(1)\\u003c/script\\u003e"
        ),
        "expected script-safe angle bracket escaping: {html}"
    );
    assert!(
        !html.contains("</script><script>") && !html.contains("ticket-xyz</script>"),
        "unescaped </script> breakout: {html}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(file_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }

    // Vault enforces per-workspace secret cap (256 user secrets).
    for i in 0..255 {
        store
            .put_credential(&w1, &c1, &json!({"name": format!("k-{i}"), "value": "v"}))
            .unwrap();
    }
    assert!(
        store
            .put_credential(&w1, &c1, &json!({"name": "over-cap", "value": "v"}))
            .is_err()
    );

    // Feature check runs before filesystem I/O in local_inference::validate when built without feature.
    if !cfg!(feature = "local-inference") {
        let missing_profile: model::Profile = serde_json::from_value(json!({
            "protocol": "local_onnx",
            "base_url": "file:///definitely/nonexistent/model/dir",
            "model": "m"
        }))
        .unwrap();
        let err = local_inference::validate(&missing_profile).unwrap_err();
        assert!(
            err.message.contains("local-inference feature"),
            "{}",
            err.message
        );
    }

    // `local_inference::fingerprint` reads a linked directory or manifest as the real one.
    #[cfg(unix)]
    {
        let real_model_dir = dir.path().join("real_model");
        std::fs::create_dir_all(&real_model_dir).unwrap();
        std::fs::write(real_model_dir.join("MODEL.json"), b"{}").unwrap();
        let link_model_dir = dir.path().join("link_model");
        std::os::unix::fs::symlink(&real_model_dir, &link_model_dir).unwrap();
        let symlink_dir_profile: model::Profile = serde_json::from_value(json!({
            "protocol": "local_onnx",
            "base_url": url::Url::from_directory_path(&link_model_dir).unwrap().as_str(),
            "model": "m"
        }))
        .unwrap();
        let real_profile: model::Profile = serde_json::from_value(json!({
            "protocol": "local_onnx",
            "base_url": url::Url::from_directory_path(&real_model_dir).unwrap().as_str(),
            "model": "m"
        }))
        .unwrap();
        let real = local_inference::fingerprint(&real_profile).unwrap();
        assert_eq!(
            local_inference::fingerprint(&symlink_dir_profile).unwrap(),
            real
        );

        let sym_manifest_dir = dir.path().join("sym_manifest_dir");
        std::fs::create_dir_all(&sym_manifest_dir).unwrap();
        std::os::unix::fs::symlink(
            real_model_dir.join("MODEL.json"),
            sym_manifest_dir.join("MODEL.json"),
        )
        .unwrap();
        let symlink_manifest_profile: model::Profile = serde_json::from_value(json!({
            "protocol": "local_onnx",
            "base_url": url::Url::from_directory_path(&sym_manifest_dir).unwrap().as_str(),
            "model": "m"
        }))
        .unwrap();
        assert_eq!(
            local_inference::fingerprint(&symlink_manifest_profile).unwrap(),
            real
        );
    }
}

static HOSTED_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct ResetHostedMode;

impl Drop for ResetHostedMode {
    fn drop(&mut self) {
        model::set_hosted_mode(false);
    }
}

#[tokio::test]
async fn m3a_request_time_hosted_ssrf_and_local_inference_enforcement() {
    let _guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    model::set_hosted_mode(true);

    let default_client = model::client().unwrap();
    // Request-time hosted client construction refuses loopback and private IPs.
    for blocked in [
        "http://127.0.0.1:8080/v1",
        "https://127.0.0.1:8443/v1",
        "https://10.0.0.5/v1",
        "https://169.254.169.254/latest",
        "https://[::1]/v1",
    ] {
        assert!(
            model::client_for_hosted_or_default(
                blocked,
                std::time::Duration::from_secs(10),
                &default_client,
            )
            .is_err(),
            "expected request-time hosted SSRF block for {blocked}"
        );
    }

    // Request-time outbound inference paths (`generate_with_credential`, `embed_role`)
    // enforce hosted URL blocking even if a pre-existing profile was already loaded.
    let loopback_profile: model::Profile = serde_json::from_value(json!({
        "protocol": "chat",
        "base_url": "http://127.0.0.1:9/v1",
        "model": "m"
    }))
    .unwrap();
    assert!(
        model::generate_with_credential(
            &default_client,
            &loopback_profile,
            "sys",
            &json!("user"),
            &json!({"type": "object", "properties": {}, "additionalProperties": false}),
            128,
            None,
        )
        .await
        .is_err()
    );
    assert!(
        model::embed_role(
            &default_client,
            &loopback_profile,
            &["hello".to_string()],
            None,
            false,
        )
        .await
        .is_err()
    );

    // Pre-existing OAuth provider URLs cannot bypass hosted SSRF at `oauth::start` time.
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("HostedOAuth").unwrap();
    let w = s(&ws, "id").to_string();
    let cap = s(&ws, "capability").to_string();
    model::set_hosted_mode(false);
    let sec = store
        .put_credential(&w, &cap, &json!({"name": "gh-s", "value": "dummy-secret"}))
        .unwrap();
    oauth::configure(
        &store,
        &w,
        &cap,
        &json!({
            "provider": "github",
            "config": {
                "client_id": "cid-1",
                "client_secret_ref": sec["credential_ref"],
                "authorization_url": "http://127.0.0.1:9/auth",
                "token_url": "http://127.0.0.1:9/token",
                "identity_url": "http://127.0.0.1:9/me",
                "scopes": ["read:user"],
                "pkce": true
            }
        }),
    )
    .unwrap();
    model::set_hosted_mode(true);
    assert!(
        oauth::start_with_initiator(
            &store,
            &w,
            &cap,
            "github",
            "https://app.example/oauth/callback/github",
            Some("initiator-hash"),
        )
        .is_err()
    );

    // `local_inference::validate_for_hosted` refuses when `GRAPHICLE_MODEL_DIR` is unset
    // or points outside `GRAPHICLE_MODEL_DIR` (checked after feature gate if disabled).
    if cfg!(feature = "local-inference") && std::env::var_os("GRAPHICLE_MODEL_DIR").is_none() {
        let model_dir = dir.path().join("model");
        std::fs::create_dir_all(&model_dir).unwrap();
        std::fs::write(model_dir.join("MODEL.json"), b"{}").unwrap();
        let local_profile: model::Profile = serde_json::from_value(json!({
            "protocol": "local_onnx",
            "base_url": url::Url::from_directory_path(&model_dir).unwrap().as_str(),
            "model": "m"
        }))
        .unwrap();
        assert!(local_inference::validate(&local_profile).is_err());
    }

    // A hosted server goes on refusing a linked model folder or manifest.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let real = dir.path().join("real_model");
        let manifest = dir.path().join("linked_manifest");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&manifest).unwrap();
        std::fs::write(real.join("MODEL.json"), b"{}").unwrap();
        symlink(&real, dir.path().join("linked_model")).unwrap();
        symlink(real.join("MODEL.json"), manifest.join("MODEL.json")).unwrap();
        for (folder, refused) in [
            ("real_model", false),
            ("linked_model", true),
            ("linked_manifest", true),
        ] {
            let folder = dir.path().join(folder);
            let profile: model::Profile = serde_json::from_value(json!({
                "protocol": "local_onnx",
                "base_url": url::Url::from_directory_path(&folder).unwrap().as_str(),
                "model": "m"
            }))
            .unwrap();
            let read = local_inference::fingerprint(&profile);
            assert_eq!(read.is_err(), refused, "{}", folder.display());
        }
    }
}

/// A server that accepts connections, counts them and answers none.
fn counting_listener() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reached.clone();
    std::thread::spawn(move || {
        for _ in listener.incoming() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (url, reached)
}

/// Hosted mode's address rule is for what a workspace supplies. The model
/// of whoever runs the server may be on loopback or a private network, and
/// a workspace cannot claim that its own profile is theirs.
#[tokio::test]
async fn hosted_mode_calls_the_operators_own_loopback_model_and_no_workspaces() {
    let _guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Hosted").unwrap();
    let (w, cap) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
    let (url, reached) = counting_listener();
    let profile = json!({"protocol": "chat", "base_url": url, "model": "m"});
    let file = dir.path().join("models.json");
    std::fs::write(
        &file,
        json!({"default_model": "own", "models": {
            "own": profile,
            "private": {"protocol": "chat", "base_url": "https://10.0.0.5/v1", "model": "m"}
        }})
        .to_string(),
    )
    .unwrap();
    model::set_hosted_mode(true);
    let base = model::Config::load(Some(&file)).unwrap();
    let config = settings::configuration(&store, &w, &base).unwrap();
    let client = model::client().unwrap();
    let embed = async |profile: &model::Profile| {
        model::embed_role(&client, profile, &["hello".to_string()], None, false)
            .await
            .unwrap_err()
            .message
    };
    let count = || reached.load(std::sync::atomic::Ordering::SeqCst);
    let refusal = embed(&config.models["own"]).await;
    assert!(!refusal.contains("Hosted mode"), "{refusal}");
    assert!(count() >= 1, "the operator's model was not called");

    // The same address, stored by a workspace: refused when it is stored,
    // when it is read, and when it is called.
    let stored = json!({"name": "mine", "profile": profile});
    let before = count();
    let error = settings::configure(&store, &w, &cap, &base, &stored).unwrap_err();
    assert!(error.message.contains("Hosted mode"), "{}", error.message);
    model::set_hosted_mode(false);
    settings::configure(&store, &w, &cap, &base, &stored).unwrap();
    let earlier = settings::configuration(&store, &w, &base).unwrap();
    model::set_hosted_mode(true);
    let error = settings::configuration(&store, &w, &base).err().unwrap();
    assert!(error.message.contains("Hosted mode"), "{}", error.message);
    let refusal = embed(&earlier.models["mine"]).await;
    assert!(refusal.contains("Hosted mode"), "{refusal}");
    assert_eq!(count(), before, "a workspace's address was called");

    // Where a profile comes from is not a field that input can set.
    let mut forged = profile.clone();
    forged["operator"] = json!(true);
    assert!(serde_json::from_value::<model::Profile>(forged).is_err());
    assert!(
        serde_json::to_value(&config.models["own"])
            .unwrap()
            .get("operator")
            .is_none()
    );
}

#[tokio::test]
async fn owns_a_workspace_gate_denies_unauthenticated_and_allows_owner_or_instance_secret() {
    let _hosted_guard = HOSTED_TEST_LOCK.lock().await;
    let _reset = ResetHostedMode;
    model::set_hosted_mode(false);
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Existing").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();

    let mut app = App::new(
        store.clone(),
        model::Config::default(),
        vec!["localhost".into()],
    )
    .unwrap();
    app.instance_secret = Some(Arc::new("instance-secret-value".into()));
    let router = api::router(app);

    // Unauthenticated POST /api/workspaces without owner_of or instance secret is denied (403).
    let unauth = Request::builder()
        .method("POST")
        .uri("/api/workspaces")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "Unauthorized"}).to_string()))
        .unwrap();
    let unauth_resp = router.clone().oneshot(unauth).await.unwrap();
    assert_eq!(unauth_resp.status(), 403);
    let unauth_body: serde_json::Value =
        serde_json::from_slice(&to_bytes(unauth_resp.into_body(), 8192).await.unwrap()).unwrap();
    assert!(
        unauth_body["error"]
            .as_str()
            .is_some_and(|m| m.contains("graphicle open")),
        "{unauth_body}"
    );

    // Authenticated owner_of succeeds (200).
    let auth_owner = Request::builder()
        .method("POST")
        .uri("/api/workspaces")
        .header("host", "localhost")
        .header("x-workspace-capability", &owner)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name": "Second", "owner_of": workspace}).to_string(),
        ))
        .unwrap();
    let owner_resp = router.clone().oneshot(auth_owner).await.unwrap();
    assert_eq!(owner_resp.status(), 200);

    // Instance secret header also succeeds (200).
    let auth_secret = Request::builder()
        .method("POST")
        .uri("/api/workspaces")
        .header("host", "localhost")
        .header(api::INSTANCE_HEADER, "instance-secret-value")
        .header("content-type", "application/json")
        .body(Body::from(json!({"name": "Third"}).to_string()))
        .unwrap();
    let secret_resp = router.oneshot(auth_secret).await.unwrap();
    assert_eq!(secret_resp.status(), 200);
}
