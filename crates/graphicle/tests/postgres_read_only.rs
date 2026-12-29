//! PostgreSQL `--read-only` (`GRAPHICLE_READ_ONLY=1`) verification:
//! dual Rust + PostgreSQL session (`default_transaction_read_only = on`)
//! enforcement, SQLite parity open checks, pure-read operations without DB
//! mutations, and `SELECT`-only role execution (supporting read-only standby
//! replicas).
//!
//! Run with `GRAPHICLE_DATABASE_URL` set (and optionally
//! `GRAPHICLE_TEST_RO_DATABASE_URL` pointing to a `SELECT`-only role on the
//! same database); without `GRAPHICLE_DATABASE_URL`, tests are skipped.

use graphicle_runtime::{
    db::{self, Database, Origin, READ_ONLY_REFUSAL},
    graph, graph_command, local, model, offboard, settings,
    store::Store,
};
use serde_json::json;
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use tempfile::TempDir;

/// Serialize tests in this binary that toggle process-global `db::set_read_only`.
static READ_ONLY_LOCK: Mutex<()> = Mutex::new(());

struct ReadOnlyGuard;

impl ReadOnlyGuard {
    fn enter() -> Self {
        db::set_read_only(true);
        Self
    }
}

impl Drop for ReadOnlyGuard {
    fn drop(&mut self) {
        db::set_read_only(false);
    }
}

fn postgres_store() -> bool {
    if !db::postgres_configured() {
        eprintln!("skipped: PostgreSQL read-only tests require GRAPHICLE_DATABASE_URL");
        return false;
    }
    true
}

fn stamp_version(data: &Path) {
    std::fs::write(
        data.join("version.json"),
        json!({"graphicle": env!("CARGO_PKG_VERSION")}).to_string(),
    )
    .unwrap();
}

#[test]
fn postgres_read_only_enforces_session_guc_rust_guards_and_parity_checks() {
    if !postgres_store() {
        return;
    }
    let _serial = READ_ONLY_LOCK.lock().unwrap();
    let dir = TempDir::new().unwrap();
    let data = dir.path().join("data");
    let store = Store::open(&data).unwrap();
    let ws = store.create_workspace("ReadOnlyPG").unwrap();
    let workspace = ws["id"].as_str().unwrap().to_string();
    let owner = ws["capability"].as_str().unwrap().to_string();
    let reg = store
        .register(
            &workspace,
            &owner,
            &json!({"project_key": "ro-pg", "name": "ro-pg"}),
        )
        .unwrap();
    let repo = reg["id"].as_str().unwrap().to_string();
    let granted = store
        .grant(
            &workspace,
            &owner,
            &json!({"role": "agent", "label": "ns-a", "memory_namespace": "ns-a", "self_review": true}),
        )
        .unwrap();
    let ns_token = granted["capability"].as_str().unwrap().to_string();
    store
        .work_state_write(
            &workspace,
            &ns_token,
            &json!({"repository_id": &repo, "list": "todo", "fields": {"task": "verify ro", "status": "todo"}}),
        )
        .unwrap();
    // Seed a pooled session while writable so we also verify pool reuse flips
    // `default_transaction_read_only` to `on` and back to `off`.
    let before_mode: String = store
        .connect()
        .unwrap()
        .query_row("SHOW default_transaction_read_only", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before_mode, "off");
    let folder = dir.path().join("proj-folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("hello.md"),
        "# ReadOnly\n\nSnapshot for graph_command.\n",
    )
    .unwrap();
    let mut session = local::Session {
        workspace: workspace.clone(),
        capability: owner.clone(),
        project: Some(repo.clone()),
    };
    local::sync(&store, &mut session, &folder, Some(&repo)).unwrap();
    let backup_dir = data.join(offboard::BACKUPS);
    let backup_file = backup_dir.join("ro-check.backup");
    std::fs::create_dir_all(&backup_dir).unwrap();
    store.backup(&backup_file).unwrap();
    let before_digest = db::data_version(&store.connect().unwrap()).unwrap();
    drop(store);

    {
        let _ro = ReadOnlyGuard::enter();

        // A folder holding only an unimported SQLite file under
        // GRAPHICLE_DATABASE_URL is refused with the import-sqlite guidance
        // even before checking version.json.
        let sqlite_only = dir.path().join("sqlite-only");
        std::fs::create_dir_all(&sqlite_only).unwrap();
        std::fs::write(sqlite_only.join(db::SQLITE_FILE), b"").unwrap();
        let err = Store::open(&sqlite_only)
            .err()
            .expect("unimported sqlite folder refused");
        assert!(err.message.contains("import-sqlite"), "{err:?}");

        // Missing version.json is refused before reading.
        let err = Store::open(&data).err().expect("missing version.json");
        assert!(err.message.contains("an unknown version"), "{err:?}");

        // Wrong version.json is refused before reading.
        std::fs::write(data.join("version.json"), br#"{"graphicle":"0.0.1"}"#).unwrap();
        let err = Store::open(&data).err().expect("mismatched version.json");
        assert!(err.message.contains("0.0.1"), "{err:?}");

        // Matching version.json opens read-only cleanly.
        stamp_version(&data);
        let ro_store = Store::open(&data).unwrap();
        let mut conn = ro_store.connect().unwrap();

        // PostgreSQL session itself has default_transaction_read_only = on.
        let mode: String = conn
            .query_row("SHOW default_transaction_read_only", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "on");

        // Rust transaction entry points refuse writes with READ_ONLY_REFUSAL.
        for err in [
            conn.transaction().err().expect("transaction refused"),
            conn.row_lock_transaction()
                .err()
                .expect("row_lock_transaction refused"),
            conn.snapshot_transaction()
                .err()
                .expect("snapshot_transaction refused"),
        ] {
            assert!(err.to_string().contains(READ_ONLY_REFUSAL), "{err}");
        }
        let copy_err = conn
            .copy_in("COPY workspaces FROM STDIN", &mut &b""[..])
            .expect_err("copy_in refused");
        assert!(
            copy_err.to_string().contains(READ_ONLY_REFUSAL),
            "{copy_err}"
        );
        let create_err = Database::for_file(&dir.path().join("new/postgres.json"), true)
            .expect_err("for_file(create=true) refused");
        assert!(
            create_err.to_string().contains(READ_ONLY_REFUSAL),
            "{create_err}"
        );
        let pg_create_err = Store::create_postgres(&dir.path().join("copy"), Origin::Import)
            .err()
            .expect("create_postgres refused");
        assert!(
            pg_create_err.message.contains(READ_ONLY_REFUSAL),
            "{pg_create_err:?}"
        );

        // Even a raw autocommit write is rejected by PostgreSQL itself (25006).
        let raw_write = conn
            .execute(
                "INSERT INTO workspaces VALUES('ro-nope','hash','nope','2026-01-01T00:00:00Z',0)",
                [],
            )
            .expect_err("raw autocommit INSERT must be refused by PostgreSQL");
        assert_eq!(raw_write.code(), Some("25006"), "{raw_write}");
        assert!(raw_write.to_string().contains("readonly"), "{raw_write}");

        // Backup is refused on PostgreSQL read-only without creating output.
        let backup_out = dir.path().join("outside.backup");
        let backup_err = ro_store
            .backup(&backup_out)
            .expect_err("PG backup refused in read-only");
        assert!(backup_err.message.contains("read-only"), "{backup_err:?}");
        assert!(!backup_out.exists());

        // Pure-read Store operations (including namespaced reads and the
        // previously write-locked read helpers) succeed without mutating the DB.
        let ws_info = ro_store.workspace(&workspace, &owner).unwrap();
        assert_eq!(ws_info["name"], "ReadOnlyPG");
        let work = ro_store
            .work_state_read(&workspace, &ns_token, &json!({"repository_id": &repo}))
            .unwrap();
        assert!(
            work["text"].as_str().unwrap_or("").contains("verify ro"),
            "{work}"
        );
        let claims = ro_store
            .claim_history(&workspace, &ns_token, &json!({"repository_id": &repo}))
            .unwrap();
        assert!(claims["claims"].is_array(), "{claims}");
        let g = graph::read(
            &ro_store,
            &workspace,
            &owner,
            &json!({"repository_id": &repo}),
        )
        .unwrap();
        assert!(g["nodes"].is_array(), "{g}");
        let st =
            settings::status(&ro_store, &workspace, &owner, &model::Config::default()).unwrap();
        assert!(st["models"].is_array(), "{st}");
        let stats = ro_store.graph_stats(&workspace, &owner, &repo).unwrap();
        assert_eq!(stats["repository_id"], repo);

        // graph_command recognizes --read-only before `graph` and reads inside
        // store.read() via Store::open when db::read_only() is set.
        let cli_args: Vec<OsString> = ["graphicle", "--read-only", "graph", "query", "x"]
            .into_iter()
            .map(OsString::from)
            .collect();
        assert_eq!(graph_command::requested(&cli_args), Some(&cli_args[3..]));
        let found_project = graph_command::project_of_folder(&data, &folder).unwrap();
        assert_eq!(found_project.0, repo);

        // offboard::plan must NOT swallow PostgreSQL read-only errors via .ok()?
        // when inspecting a valid backup archive in `backups/`.
        let offboard_err = offboard::plan(&ro_store, &session, &repo)
            .expect_err("offboard::plan must propagate PG read-only refusal");
        assert!(
            offboard_err.message.contains("read-only") || offboard_err.message.contains("readonly"),
            "{offboard_err:?}"
        );

        // Namespaced write fails cleanly in read-only mode.
        let write_err = ro_store
            .work_state_write(
                &workspace,
                &ns_token,
                &json!({"repository_id": &repo, "list": "todo", "fields": {"task": "blocked", "status": "todo"}}),
            )
            .expect_err("work_state_write refused in read-only");
        assert!(write_err.message.contains("read-only"), "{write_err:?}");

        // Nothing changed in the PostgreSQL schema (including last_read_at).
        let after_digest = db::data_version(&conn).unwrap();
        assert_eq!(after_digest, before_digest);
    }

    // After leaving read-only mode, pooled sessions reset back to writable.
    let store = Store::open(&data).unwrap();
    let restored_mode: String = store
        .connect()
        .unwrap()
        .query_row("SHOW default_transaction_read_only", [], |r| r.get(0))
        .unwrap();
    assert_eq!(restored_mode, "off");
}

#[test]
fn postgres_read_only_works_with_select_only_role() {
    if !postgres_store() {
        return;
    }
    let Ok(ro_url) = std::env::var("GRAPHICLE_TEST_RO_DATABASE_URL") else {
        eprintln!(
            "skipped: set GRAPHICLE_TEST_RO_DATABASE_URL to test with a SELECT-only PostgreSQL role"
        );
        return;
    };
    if ro_url.trim().is_empty() {
        return;
    }
    let _serial = READ_ONLY_LOCK.lock().unwrap();
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let docs = dir.path().join("docs");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("replica.md"),
        "# Replica\n\nStandby replicas serve read-only queries with SELECT-only privileges.\n",
    )
    .unwrap();

    // Sync a project using the writable app role.
    let sync = Command::new(env!("CARGO_BIN_EXE_graphicle"))
        .current_dir(&docs)
        .env("HOME", &home)
        .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
        .env_remove("GRAPHICLE_READ_ONLY")
        .arg("--data-dir")
        .arg(&data)
        .args(["sync", ".", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        sync.status.success(),
        "{}",
        String::from_utf8_lossy(&sync.stderr)
    );

    // Grant USAGE on the created schema and SELECT on all its tables (and
    // EXECUTE on functions) to the SELECT-only role `graphicle_ro`.
    let store = Store::open(&data).unwrap();
    let schema = store.schema().to_string();
    let db = store.connect().unwrap();
    let ro_user = ro_url
        .split("://")
        .nth(1)
        .and_then(|rest| rest.split('@').next())
        .and_then(|u| u.split(':').next())
        .unwrap_or("graphicle_ro");
    assert!(db::valid_identifier(ro_user));
    db.execute_batch(&format!(
        "GRANT USAGE ON SCHEMA \"{schema}\" TO \"{ro_user}\"; \
         GRANT SELECT ON ALL TABLES IN SCHEMA \"{schema}\" TO \"{ro_user}\"; \
         GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA \"{schema}\" TO \"{ro_user}\";"
    ))
    .unwrap();
    let before_digest = db::data_version(&db).unwrap();
    drop(db);
    drop(store);

    // Run CLI read-only queries strictly as the SELECT-only role.
    let run_ro = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_graphicle"))
            .current_dir(&docs)
            .env("HOME", &home)
            .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
            .env("GRAPHICLE_DATABASE_URL", &ro_url)
            .env("GRAPHICLE_READ_ONLY", "1")
            .arg("--data-dir")
            .arg(&data)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };

    let ctx = run_ro(&["context", "How do standby replicas serve queries?"]);
    assert!(
        ctx.status.success(),
        "context failed under SELECT-only role: {}",
        String::from_utf8_lossy(&ctx.stderr)
    );
    assert!(
        String::from_utf8_lossy(&ctx.stdout).contains("replica.md"),
        "{}",
        String::from_utf8_lossy(&ctx.stdout)
    );

    let status = run_ro(&["status", "--json"]);
    assert!(
        status.status.success(),
        "status failed under SELECT-only role: {}",
        String::from_utf8_lossy(&status.stderr)
    );

    let refused = run_ro(&["sync", "."]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("read-only"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );

    // Also verify local::session works cleanly under read-only mode.
    {
        let _ro = ReadOnlyGuard::enter();
        let ro_store = Store::open(&data).unwrap();
        let session = local::session(&ro_store, false).unwrap();
        assert!(!session.workspace.is_empty());
    }

    // Confirm zero database writes occurred.
    let db = db::open_existing(&data).unwrap();
    assert_eq!(db::data_version(&db).unwrap(), before_digest);
}
