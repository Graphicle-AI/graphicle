use graphicle_runtime::{
    Error,
    jobs::{self, Job, Worker},
    model, params, passage_index, projection,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn sync_files(store: &Store, workspace: &str, key: &str, repo: &str, files: &[(&str, &str)]) {
    let status = store
        .project_status(workspace, key, &json!({"repository_id": repo}))
        .unwrap();
    let manifest: Vec<Value> = files
        .iter()
        .map(|(path, content)| {
            json!({
                "path": path,
                "sha256": graphicle_memory::text::sha256(content.as_bytes()),
                "bytes": content.len(),
            })
        })
        .collect();
    let begin = store
        .sync_prepare(
            workspace,
            key,
            &json!({
                "repository_id": repo,
                "expected_snapshot": status["repository"]["snapshot"],
                "manifest": manifest,
            }),
        )
        .unwrap();
    let upload: Vec<Value> = files
        .iter()
        .map(|(path, content)| json!({"path": path, "content": content}))
        .collect();
    store
        .sync_upload(
            workspace,
            key,
            &json!({
                "repository_id": repo,
                "sync_id": begin["sync_id"],
                "files": upload,
            }),
        )
        .unwrap();
    store
        .sync_commit(
            workspace,
            key,
            &json!({
                "repository_id": repo,
                "sync_id": begin["sync_id"],
            }),
        )
        .unwrap();
}

#[tokio::test]
async fn worker_once_job_skips_projection_cleanup_while_worker_once_runs_it() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("OnceJob").unwrap();
    let workspace = s(&ws, "id").to_string();
    let key = s(&ws, "capability").to_string();
    let repo = s(
        &store
            .register(&workspace, &key, &json!({"project_key":"oj","name":"oj"}))
            .unwrap(),
        "id",
    )
    .to_string();
    let worker = Worker::new(store.clone(), model::Config::default()).unwrap();

    // Idle store with no pending cleanups or queued jobs returns false cleanly.
    assert!(!projection::once(&store, &worker.client).await.unwrap());
    assert!(!worker.once_job().await.unwrap());

    // Queue a pending cleanup entry and confirm `once_job` skips cleanup while `once` processes it.
    store
        .transaction(|db| {
            db.execute(
                "INSERT INTO am_projection_cleanup(id,workspace_id,scope,kind,config,config_hash,revision,state,not_before,reason,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                graphicle_runtime::params![
                    "cleanup-m2-1",
                    &workspace,
                    &repo,
                    "bogus",
                    "{}",
                    "cfg-hash",
                    1,
                    "pending",
                    "2000-01-01T00:00:00Z",
                    "test",
                    "2026-01-01T00:00:00Z",
                    "2026-01-01T00:00:00Z"
                ],
            )?;
            Ok(())
        })
        .unwrap();

    assert!(!worker.once_job().await.unwrap());
    let attempts_after_job: i64 = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT attempts FROM am_projection_cleanup WHERE id='cleanup-m2-1'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(attempts_after_job, 0);

    assert!(worker.once().await.unwrap());
    let attempts_after_once: i64 = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT attempts FROM am_projection_cleanup WHERE id='cleanup-m2-1'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(attempts_after_once, 1);
}

#[test]
fn indexed_query_fuses_reviewed_memories_with_passage_index() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("IndexedMemory").unwrap();
    let workspace = s(&ws, "id").to_string();
    let key = s(&ws, "capability").to_string();
    let repo = s(
        &store
            .register(&workspace, &key, &json!({"project_key":"im","name":"im"}))
            .unwrap(),
        "id",
    )
    .to_string();

    sync_files(
        &store,
        &workspace,
        &key,
        &repo,
        &[
            (
                "gateway.rs",
                "pub fn verify_gateway_token(token: &str) -> bool { !token.is_empty() }\n",
            ),
            (
                "notes.md",
                "# Gateway notes\n\nTokens must pass verify_gateway_token before routing.\n",
            ),
        ],
    );
    passage_index::update(&store, &repo, true).unwrap();

    store
        .note(
            &workspace,
            &key,
            &json!({
                "repository_id": repo,
                "title": "Gateway token invariant",
                "body": "Always verify_gateway_token on gateway requests.",
                "dependencies": ["gateway.rs"],
            }),
        )
        .unwrap();

    let packet = store
        .project_context(
            &workspace,
            &key,
            &json!({
                "repository_id": repo,
                "question": "How is verify_gateway_token checked?",
            }),
        )
        .unwrap();

    assert_eq!(packet["passage_index"]["status"], "ready", "{packet}");
    let memories = packet["memories"].as_array().unwrap();
    assert!(
        memories
            .iter()
            .any(|m| m["title"] == "Gateway token invariant"),
        "{memories:?}"
    );
    let evidence = packet["evidence"].as_array().unwrap();
    assert!(
        evidence
            .iter()
            .any(|e| s(e, "id") == "file:gateway.rs" || s(e, "id") == "file:notes.md"),
        "{evidence:?}"
    );
}

#[test]
fn document_versions_checks_single_document_acl_and_freshness() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("DocVersions").unwrap();
    let workspace = s(&ws, "id").to_string();
    let key = s(&ws, "capability").to_string();
    let repo = s(
        &store
            .register(&workspace, &key, &json!({"project_key":"dv","name":"dv"}))
            .unwrap(),
        "id",
    )
    .to_string();

    let reader_a = store
        .grant(
            &workspace,
            &key,
            &json!({"role":"reader","label":"allowed"}),
        )
        .unwrap();
    let reader_b = store
        .grant(&workspace, &key, &json!({"role":"reader","label":"denied"}))
        .unwrap();

    let conn = store
        .connector_add(
            &workspace,
            &key,
            &json!({
                "repository_id": repo,
                "kind": "jsonl",
                "name": "Restricted",
                "config": {
                    "acl": {
                        "workspace_readers": false,
                        "credentials": [s(&reader_a, "id")]
                    }
                }
            }),
        )
        .unwrap();
    let connector_id = s(&conn, "id").to_string();

    store
        .import_documents(
            &workspace,
            &key,
            &json!({
                "repository_id": repo,
                "connector_id": connector_id,
                "documents": [{"id":"d1","title":"Doc 1","content":"private content"}],
            }),
        )
        .unwrap();

    let allowed = store
        .document_versions(
            &workspace,
            s(&reader_a, "capability"),
            &json!({
                "repository_id": repo,
                "connector_id": connector_id,
                "document_id": "d1",
                "include_content": true,
            }),
        )
        .unwrap();
    assert_eq!(allowed["versions"].as_array().unwrap().len(), 1);
    assert_eq!(allowed["content_included"], false);

    let denied = store.document_versions(
        &workspace,
        s(&reader_b, "capability"),
        &json!({
            "repository_id": repo,
            "connector_id": connector_id,
            "document_id": "d1",
        }),
    );
    assert!(denied.is_err());
}

fn snapshot_tree(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(folder).unwrap().display().to_string();
            if path.is_dir() {
                out.insert(format!("{name}/"), Vec::new());
                stack.push(path);
            } else {
                out.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

#[test]
fn read_only_refuses_mutating_fresh_and_prompt_hook_note_writes() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("lib.rs"), "pub fn stable() -> u32 { 1 }\n").unwrap();

    let run_cli = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        cmd.current_dir(&project)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
            .arg("--data-dir")
            .arg(&data)
            .args(args);
        cmd.output().unwrap()
    };

    assert!(run_cli(&["init"]).status.success());
    let synced = run_cli(&["sync", ".", "--no-graph"]);
    assert!(
        synced.status.success(),
        "{}",
        String::from_utf8_lossy(&synced.stderr)
    );
    let _ = std::fs::remove_dir_all(data.join("fresh"));
    let before = snapshot_tree(&data);

    let quiet_ro = run_cli(&["--read-only", "sync", "--quiet", "."]);
    assert!(!quiet_ro.status.success());
    let stderr = String::from_utf8_lossy(&quiet_ro.stderr);
    assert!(stderr.contains("read-only"), "{stderr}");
    assert_eq!(snapshot_tree(&data), before);
    assert!(!data.join("hooks").exists());

    // Prompt hook prints context JSON in read-only mode without creating `hooks/prompt-context-notes.json`.
    use std::io::Write;
    use std::process::Stdio;
    let mut hook_cmd = Command::new(env!("CARGO_BIN_EXE_graphicle"));
    hook_cmd
        .current_dir(&project)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
        .arg("--read-only")
        .arg("--data-dir")
        .arg(&data)
        .args(["hook", "claude-code", "promptcontext"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = hook_cmd.spawn().unwrap();
    let payload = json!({
        "session_id": "ro-m2-session",
        "cwd": project,
        "prompt": "Where is pub fn stable defined in lib.rs and how does it work?",
    })
    .to_string();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let hook_out = child.wait_with_output().unwrap();
    assert!(
        hook_out.status.success(),
        "{}",
        String::from_utf8_lossy(&hook_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&hook_out.stdout);
    let parsed: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("expected JSON from promptcontext hook, got `{stdout}`: {e}");
    });
    assert!(parsed.get("hookSpecificOutput").is_some(), "{parsed}");
    assert!(!data.join("hooks").exists());
    assert_eq!(snapshot_tree(&data), before);
}

#[test]
fn finish_job_and_expire_leases_refuse_retry_for_unknown_usage_and_started() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("RetryGuard").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let owner_hash = graphicle_memory::text::sha256(owner.as_bytes());
    let repo = s(
        &store
            .register(&workspace, &owner, &json!({"project_key":"rg","name":"rg"}))
            .unwrap(),
        "id",
    )
    .to_string();
    let db = store.connect().unwrap();
    for (job_id, lease, until) in [
        ("job-unknown", "lease-u", "2099-01-01T00:00:00Z"),
        ("job-started", "lease-s", "2000-01-01T00:00:00Z"),
        ("job-clean", "lease-c", "2000-01-01T00:00:00Z"),
    ] {
        db.execute(
            "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,lease_token,lease_until,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                job_id,
                &repo,
                "reflect",
                format!("ih-{job_id}"),
                "running",
                "{}",
                &owner_hash,
                1,
                3,
                lease,
                until,
                "2000-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z"
            ],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,created_at) VALUES(?,?,?,?,?,?,?)",
        params!["res-u", "job-unknown", "rh-u", "unknown_usage", 10, 0, "2026-01-01T00:00:00Z"],
    )
    .unwrap();
    db.execute(
        "INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,created_at) VALUES(?,?,?,?,?,?,?)",
        params!["res-s", "job-started", "rh-s", "started", 10, 0, "2026-01-01T00:00:00Z"],
    )
    .unwrap();

    let unknown_job = Job {
        id: "job-unknown".into(),
        repository: repo.clone(),
        workspace: workspace.clone(),
        principal_hash: owner_hash.clone(),
        lease: "lease-u".into(),
        kind: "reflect".into(),
        payload: json!({}),
    };
    store
        .finish_job(&unknown_job, Err(Error::bad("upstream timeout")))
        .unwrap();
    store.peek_ready_kind().unwrap();

    let state_of = |job_id: &str| -> String {
        db.query_row("SELECT state FROM am_jobs WHERE id=?", [job_id], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(state_of("job-unknown"), "failed");
    assert_eq!(state_of("job-started"), "failed");
    assert_eq!(state_of("job-clean"), "retry");
}

/// A job whose model call met a short outage runs again; one whose call was
/// refused, or ended without a known bill for another reason, does not.
#[test]
fn a_job_is_retried_after_a_short_outage_only() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Outage").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let owner_hash = graphicle_memory::text::sha256(owner.as_bytes());
    let repo = s(
        &store
            .register(&workspace, &owner, &json!({"project_key":"o","name":"o"}))
            .unwrap(),
        "id",
    )
    .to_string();
    let db = store.connect().unwrap();
    let running = |job: &str, attempt: i64, until: &str| {
        db.execute(
            "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,lease_token,lease_until,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                job, &repo, "reflect", format!("ih-{job}"), "running", "{}", &owner_hash,
                attempt, 3, format!("lease-{job}"), until, "2000-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"
            ],
        )
        .unwrap();
    };
    let call = |job: &str, state: &str, error: &str| {
        db.execute(
            "INSERT INTO am_call_reservations(id,job_id,request_hash,state,input_reserved,output_reserved,error,created_at) VALUES(?,?,?,?,?,?,?,?)",
            params![
                format!("call-{job}"), job, format!("rh-{job}"), state, 10, 0, error,
                "2026-01-01T00:00:00Z"
            ],
        )
        .unwrap();
    };
    let state_of = |job: &str| -> String {
        db.query_row("SELECT state FROM am_jobs WHERE id=?", [job], |r| r.get(0))
            .unwrap()
    };
    for (job, attempt, error, after) in [
        ("limit", 1, "Provider returned HTTP 429: slow down", "retry"),
        ("server", 2, "Provider returned HTTP 503", "retry"),
        (
            "timeout",
            1,
            "Provider request timed out; usage may be unknown",
            "retry",
        ),
        ("last", 3, "Provider returned HTTP 503", "failed"),
        (
            "refused",
            1,
            "Provider returned HTTP 400: no such",
            "failed",
        ),
        ("no-json", 1, "Provider did not return JSON", "failed"),
    ] {
        running(job, attempt, "2099-01-01T00:00:00Z");
        call(job, "unknown_usage", error);
        let leased = Job {
            id: job.into(),
            repository: repo.clone(),
            workspace: workspace.clone(),
            principal_hash: owner_hash.clone(),
            lease: format!("lease-{job}"),
            kind: "reflect".into(),
            payload: json!({}),
        };
        store.finish_job(&leased, Err(Error::bad(error))).unwrap();
        assert_eq!(state_of(job), after, "{job}");
    }
    // Workers that stopped: the calls of an earlier run decide the same way.
    running("stopped-limit", 2, "2000-01-01T00:00:00Z");
    call(
        "stopped-limit",
        "unknown_usage",
        "Provider returned HTTP 429",
    );
    running("stopped-refused", 2, "2000-01-01T00:00:00Z");
    call(
        "stopped-refused",
        "unknown_usage",
        "Provider returned HTTP 400",
    );
    running("stopped-last", 3, "2000-01-01T00:00:00Z");
    store.peek_ready_kind().unwrap();
    assert_eq!(state_of("stopped-limit"), "retry");
    assert_eq!(state_of("stopped-refused"), "failed");
    assert_eq!(state_of("stopped-last"), "failed");
}

#[test]
fn link_job_aborts_early_without_doc_links_on_lease_conflict() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("LinkAbort").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let owner_hash = graphicle_memory::text::sha256(owner.as_bytes());
    let repo = s(
        &store
            .register(&workspace, &owner, &json!({"project_key":"la","name":"la"}))
            .unwrap(),
        "id",
    )
    .to_string();

    sync_files(
        &store,
        &workspace,
        &owner,
        &repo,
        &[
            (
                "wire.py",
                "def parse_header(line):\n    return line.strip()\n",
            ),
            ("guide.md", "# Guide\n\nCalls `parse_header`.\n"),
        ],
    );

    let db = store.connect().unwrap();
    db.execute(
        "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,lease_token,lease_until,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            "job-link-stale",
            &repo,
            "link",
            "ih-link-stale",
            "running",
            "{}",
            &owner_hash,
            1,
            3,
            "active-lease",
            "2099-01-01T00:00:00Z",
            "2000-01-01T00:00:00Z",
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:00Z"
        ],
    )
    .unwrap();

    let stale_job = Job {
        id: "job-link-stale".into(),
        repository: repo.clone(),
        workspace,
        principal_hash: owner_hash,
        lease: "wrong-lease".into(),
        kind: "link".into(),
        payload: json!({}),
    };
    let err = jobs::run_link(&store, &stale_job).unwrap_err();
    assert_eq!(err.status, axum::http::StatusCode::CONFLICT);
    let link_rows: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_doc_links WHERE repository_id=?",
            [&repo],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(link_rows, 0);
}

#[tokio::test]
async fn with_lease_heartbeat_async_renews_lease_and_stops_on_completion() {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Heartbeat").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let owner_hash = graphicle_memory::text::sha256(owner.as_bytes());
    let repo = s(
        &store
            .register(&workspace, &owner, &json!({"project_key":"hb","name":"hb"}))
            .unwrap(),
        "id",
    )
    .to_string();

    let initial_until = "2020-01-01T00:00:00Z";
    {
        let db = store.connect().unwrap();
        db.execute(
            "INSERT INTO am_jobs(id,repository_id,kind,input_hash,state,payload,principal_hash,attempt,max_attempts,lease_token,lease_until,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                "job-hb",
                &repo,
                "reflect",
                "ih-hb",
                "running",
                "{}",
                &owner_hash,
                1,
                3,
                "lease-hb",
                initial_until,
                "2000-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:00Z"
            ],
        )
        .unwrap();
    }
    let job = Job {
        id: "job-hb".into(),
        repository: repo,
        workspace,
        principal_hash: owner_hash,
        lease: "lease-hb".into(),
        kind: "reflect".into(),
        payload: json!({}),
    };
    let value = jobs::with_lease_heartbeat_async(
        &store,
        &job,
        std::time::Duration::from_millis(15),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            42
        },
    )
    .await;
    assert_eq!(value, 42);
    let db = store.connect().unwrap();
    let renewed_until: String = db
        .query_row(
            "SELECT lease_until FROM am_jobs WHERE id='job-hb'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_ne!(renewed_until, initial_until);
}
