//! Milestone 1 DB hardening regression tests: PostgreSQL 16-18 & SQLite parity
//! for `temporal_graph` (`42601` fix), `functions.sql` JSON path unquoting and
//! `\u0000` sanitization, `embedding_cache` DDL gating, `Batch::flush` uncached
//! execution, `storage.prune` pending/preparing sync blob preservation, and
//! `invalidation` recursive CTE / prefix range / batched freshness.

use base64::Engine as _;
use graphicle::graph::Graph;
use graphicle_runtime::{
    db::{self, params},
    documents,
    embedding_cache::Cache,
    graph_projection, graph_tools, invalidation, projection,
    store::{Store, s},
    temporal_graph,
};
use serde_json::json;
use std::io::{Cursor, Write as _};
use tempfile::TempDir;

fn setup_store() -> (TempDir, Store, String, String, String) {
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let ws = store.create_workspace("Hardening").unwrap();
    let workspace = s(&ws, "id").to_string();
    let owner = s(&ws, "capability").to_string();
    let reg = store
        .register(
            &workspace,
            &owner,
            &json!({"project_key": "hardening", "name": "Hardening"}),
        )
        .unwrap();
    let repo = s(&reg, "id").to_string();
    (dir, store, workspace, owner, repo)
}

/// R1-PG1: `temporal_graph::aliases_at` and `hyperedges_at` include `AS ranked`
/// on inner subqueries so PostgreSQL 16-18 does not fail with SQLSTATE 42601.
#[test]
fn temporal_graph_aliases_and_hyperedges_at_work_on_either_engine() {
    let (_dir, store, _ws, _owner, repo) = setup_store();
    let db = store.connect().unwrap();
    temporal_graph::alias_event(
        &db,
        &repo,
        &json!({"id": "prop-1", "from_node": "n_b", "to_node": "n_a"}),
        true,
        100,
        100,
    )
    .unwrap();
    db.execute(
        "INSERT INTO gf_hyperedges(repository_id,hyperedge_id,episode,relation,members,attributes,active,valid_us,recorded_us) VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            repo,
            "he-1",
            "ep-1",
            "co_changes",
            json!(["n_a", "n_b"]).to_string(),
            "{}",
            1,
            100,
            100
        ],
    )
    .unwrap();

    let aliases = temporal_graph::aliases_at(&db, &repo, 200, 200).unwrap();
    assert_eq!(aliases.find("n_b"), Some("n_a"));

    let graph = Graph::from_node_link(
        &json!({
            "directed": true,
            "multigraph": true,
            "nodes": [{"id": "n_a", "label": "a"}, {"id": "n_b", "label": "b"}],
            "links": []
        }),
        "links",
    )
    .unwrap();
    let (hyperedges, truncated) =
        temporal_graph::hyperedges_at(&db, &repo, 200, 200, &graph).unwrap();
    assert!(!truncated);
    assert_eq!(hyperedges.len(), 1);
    assert_eq!(hyperedges[0]["hyperedge_id"], "he-1");
}

/// R1-PG2: `graphicle_json_path` unquotes SQLite double-quoted segments
/// (`$."jira"`, `$."a.b"`, `$."a\"b"`) and `"json"`/`json_set`/`json_remove`
/// sanitize `\u0000` via `graphicle_json(doc)::jsonb`.
#[test]
fn functions_sql_json_path_quoted_keys_and_nul_sanitization() {
    if !db::postgres_configured() {
        eprintln!("skipped: PostgreSQL functions.sql test requires GRAPHICLE_DATABASE_URL");
        return;
    }
    let (_dir, store, _ws, _owner, _repo) = setup_store();
    let db = store.connect().unwrap();

    let doc = r#"{"jira":"atlassian","a.b":"dotted","a\"b":"quoted","arr":[{"k":"val"}]}"#;
    let jira: Option<String> = db
        .query_row("SELECT json_extract(?, '$.\"jira\"')", [doc], |r| r.get(0))
        .unwrap();
    assert_eq!(jira.as_deref(), Some("atlassian"));

    let dotted: Option<String> = db
        .query_row("SELECT json_extract(?, '$.\"a.b\"')", [doc], |r| r.get(0))
        .unwrap();
    assert_eq!(dotted.as_deref(), Some("dotted"));

    let escaped: Option<String> = db
        .query_row(r#"SELECT json_extract(?, '$."a\"b"')"#, [doc], |r| r.get(0))
        .unwrap();
    assert_eq!(escaped.as_deref(), Some("quoted"));

    let indexed: Option<String> = db
        .query_row("SELECT json_extract(?, '$.arr[0].k')", [doc], |r| r.get(0))
        .unwrap();
    assert_eq!(indexed.as_deref(), Some("val"));

    let nul_doc = r#"{"a":"x\u0000y","b":1}"#;
    let as_json: String = db
        .query_row(r#"SELECT "json"(?)::text"#, [nul_doc], |r| r.get(0))
        .unwrap();
    assert!(as_json.contains(r"\u0000"), "{as_json}");

    let set_doc: String = db
        .query_row("SELECT json_set(?, '$.\"a.b\"', 'ok')", [nul_doc], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(set_doc.contains("\"a.b\""), "{set_doc}");

    let removed_doc: String = db
        .query_row("SELECT json_remove(?, '$.b')", [nul_doc], |r| r.get(0))
        .unwrap();
    assert!(!removed_doc.contains("\"b\""), "{removed_doc}");
}

/// [PERF]-1: Repeated `Cache::open` does not bump `Database::schema_generation()`
/// or wipe pooled PG prepared statements once `am_embedding_cache` exists.
#[test]
fn embedding_cache_open_does_not_bump_generation_or_wipe_statements() {
    let dir = TempDir::new().unwrap();
    let cache_path = dir.path().join("cache.sqlite");
    let first = Cache::open(&cache_path, "model-1").unwrap();
    first.put([("hello", [1.0, 2.0].as_slice())]).unwrap();
    drop(first);

    let db = db::Database::for_file(&cache_path, false).unwrap();
    let gen_after_first = db.schema_generation();
    let conn = db.connect().unwrap();
    let _: i64 = conn
        .prepare_cached("SELECT count(*) FROM am_embedding_cache")
        .unwrap()
        .query_row([], |r| r.get(0))
        .unwrap();
    let cached_before = conn.cached_statement_count();
    drop(conn);

    for i in 0..10 {
        let handle = Cache::open(&cache_path, &format!("model-{i}")).unwrap();
        if i == 1 {
            assert_eq!(handle.get("hello").unwrap(), Some(vec![1.0, 2.0]));
        } else {
            assert_eq!(handle.get("hello").unwrap(), None);
        }
    }
    let hit = Cache::open(&cache_path, "model-1").unwrap();
    assert_eq!(hit.get("hello").unwrap(), Some(vec![1.0, 2.0]));
    drop(hit);
    assert_eq!(
        db.schema_generation(),
        gen_after_first,
        "Cache::open must not run DDL or bump schema generation after table exists"
    );

    let conn = db.connect().unwrap();
    if let (Some(before), Some(after)) = (cached_before, conn.cached_statement_count()) {
        assert!(
            after >= before,
            "pooled Session.statements must not be cleared on subsequent Cache::open: before={before}, after={after}"
        );
    }
}

/// [PERF]-2: `Batch::flush` executes variable-width multi-row statements via
/// an uncached path so `Session.statements` (`STATEMENT_CACHE=512`) never
/// accumulates variable-width batch SQL strings.
#[test]
fn batch_flush_does_not_thrash_session_statement_cache() {
    let (_dir, store, ws, _owner, _repo) = setup_store();
    let db = store.connect().unwrap();
    let _: i64 = db
        .query_row("SELECT count(*) FROM workspaces", [], |r| r.get(0))
        .unwrap();
    let cached_before = db.cached_statement_count();

    let mut total = 0i64;
    for width_rows in 1..=25 {
        let mut batch = db.batch(
            "INSERT INTO gf_stale(workspace,kind,id,reason,since) VALUES",
            5,
            " ON CONFLICT(workspace,kind,id) DO UPDATE SET reason=excluded.reason",
        );
        for row in 0..width_rows {
            batch
                .push(params![
                    &ws,
                    "chunk",
                    format!("batch-{width_rows}-{row}"),
                    "test",
                    "2026-01-01T00:00:00Z"
                ])
                .unwrap();
            total += 1;
        }
        batch.flush().unwrap();
    }

    assert_eq!(db.cached_statement_count(), cached_before);
    let stored: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_stale WHERE workspace=?",
            [&ws],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, total);
}

/// P0-PRUNE-PENDING: `storage.prune` preserves `repo_objects` blobs referenced
/// by `repo_syncs` in `'pending'` or `'preparing'` state.
#[test]
fn storage_prune_preserves_pending_and_preparing_sync_blobs() {
    let (_dir, store, ws, owner, repo) = setup_store();
    // Commit an initial snapshot.
    let v1 = "initial\n";
    let v1_sha = graphicle_memory::text::sha256(v1.as_bytes());
    let prep = store
        .sync_prepare(
            &ws,
            &owner,
            &json!({
                "repository_id": &repo,
                "expected_snapshot": "",
                "manifest": [{"path": "v1.txt", "sha256": &v1_sha, "bytes": v1.len()}]
            }),
        )
        .unwrap();
    store
        .sync_upload(
            &ws,
            &owner,
            &json!({
                "repository_id": &repo,
                "sync_id": &prep["sync_id"],
                "files": [{"path": "v1.txt", "content": v1}]
            }),
        )
        .unwrap();
    let committed = store
        .sync_commit(
            &ws,
            &owner,
            &json!({"repository_id": &repo, "sync_id": &prep["sync_id"]}),
        )
        .unwrap();
    let head_snap = committed["snapshot"].as_str().unwrap().to_string();

    // Create a `pending` sync with uploaded blob.
    let pend_body = "pending sync content\n";
    let pend_sha = graphicle_memory::text::sha256(pend_body.as_bytes());
    let pend_prep = store
        .sync_prepare(
            &ws,
            &owner,
            &json!({
                "repository_id": &repo,
                "expected_snapshot": &head_snap,
                "manifest": [
                    {"path": "v1.txt", "sha256": &v1_sha, "bytes": v1.len()},
                    {"path": "pend.txt", "sha256": &pend_sha, "bytes": pend_body.len()}
                ]
            }),
        )
        .unwrap();
    store
        .sync_upload(
            &ws,
            &owner,
            &json!({
                "repository_id": &repo,
                "sync_id": &pend_prep["sync_id"],
                "files": [{"path": "pend.txt", "content": pend_body}]
            }),
        )
        .unwrap();

    // Create a `preparing` sync and seed its blob in `repo_objects`, plus an
    // unreferenced orphan blob that SHOULD be pruned.
    let prep_body = "preparing sync content\n";
    let prep_sha = graphicle_memory::text::sha256(prep_body.as_bytes());
    let orphan_body = "orphan content\n";
    let orphan_sha = graphicle_memory::text::sha256(orphan_body.as_bytes());
    store
        .sync_prepare(
            &ws,
            &owner,
            &json!({
                "repository_id": &repo,
                "expected_snapshot": &head_snap,
                "manifest_complete": false,
                "manifest": [{"path": "prep.txt", "sha256": &prep_sha, "bytes": prep_body.len()}]
            }),
        )
        .unwrap();
    {
        let db = store.connect().unwrap();
        db.execute(
            "INSERT INTO repo_objects VALUES(?,?,?,?) ON CONFLICT DO NOTHING",
            params![&repo, &prep_sha, prep_body, prep_body.len() as i64],
        )
        .unwrap();
        db.execute(
            "INSERT INTO repo_objects VALUES(?,?,?,?) ON CONFLICT DO NOTHING",
            params![&repo, &orphan_sha, orphan_body, orphan_body.len() as i64],
        )
        .unwrap();
    }

    store
        .maintain(
            &ws,
            &owner,
            "storage.prune",
            &json!({"repository_id": &repo, "keep_snapshots": 1}),
        )
        .unwrap();

    let db = store.connect().unwrap();
    let has = |sha: &str| -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM repo_objects WHERE repository_id=? AND sha256=?)",
            params![&repo, sha],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert!(has(&v1_sha), "committed head blob kept");
    assert!(has(&pend_sha), "pending sync blob must be preserved");
    assert!(has(&prep_sha), "preparing sync blob must be preserved");
    assert!(!has(&orphan_sha), "orphan unreferenced blob must be pruned");
}

/// [LOCK]-14: `Store::graph_stats` works via `authorized_read`.
#[test]
fn retention_graph_stats_reads_cleanly() {
    let (_dir, store, ws, owner, repo) = setup_store();
    let stats = store.graph_stats(&ws, &owner, &repo).unwrap();
    assert_eq!(stats["repository_id"], repo);
}

/// [PERF]-7: Recursive CTE invalidation, `COLLATE "C"` range prefix clearing,
/// and batched `repository_freshness_scoped`.
#[test]
fn invalidation_cte_prefix_and_freshness_parity() {
    let (_dir, store, ws, owner, repo) = setup_store();
    let ns_a = store
        .grant(
            &ws,
            &owner,
            &json!({"role":"agent","label":"ns-a","memory_namespace":"ns-a","self_review":true}),
        )
        .unwrap();
    let token_a = s(&ns_a, "capability").to_string();
    let mem_a = store
        .authorized(&ws, &token_a, "propose", |db, p| {
            let mem_id = "mem-a-1".to_string();
            db.execute(
                "INSERT INTO repo_memories(id,repository_id,kind,revision,state,title,body,data,created_at,updated_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    &mem_id,
                    &repo,
                    "decision",
                    1,
                    "reviewed",
                    "t",
                    "b",
                    "{}",
                    "2026-01-01T00:00:00Z",
                    "2026-01-01T00:00:00Z",
                    p.memory_scope().bind()
                ],
            )?;
            invalidation::record_dependency(
                db,
                &ws,
                (invalidation::MEMORY, &mem_id),
                (invalidation::FILE, &invalidation::file_id(&repo, "a.rs")),
            )?;
            invalidation::record_dependency(
                db,
                &ws,
                (
                    invalidation::EMBEDDING,
                    &format!("{repo}:memory:{mem_id}"),
                ),
                (invalidation::MEMORY, &mem_id),
            )?;
            invalidation::mark_stale(
                db,
                &ws,
                invalidation::GRAPH_NODE,
                &format!("{repo}:node1"),
                "test",
            )?;
            invalidation::mark_stale(
                db,
                &ws,
                invalidation::GRAPH_NODE,
                &format!("{repo}0:other"),
                "test",
            )?;
            invalidation::invalidate_source(
                db,
                &ws,
                (invalidation::FILE, &invalidation::file_id(&repo, "a.rs")),
                "edited",
            )?;
            Ok((mem_id, p.memory_scope().clone()))
        })
        .unwrap();

    // Private namespace sees its stale memory & embedding; shared owner does not;
    // `clear_stale_prefix` removes only `repo:` and leaves `repo0:`.
    store
        .authorized_read(&ws, &token_a, "read", |db, p| {
            let f = invalidation::repository_freshness_scoped(db, &ws, &repo, p.memory_scope())?;
            assert_eq!(f.by_kind.get(invalidation::MEMORY), Some(&1));
            assert_eq!(f.by_kind.get(invalidation::EMBEDDING), Some(&1));
            assert_eq!(f.by_kind.get(invalidation::GRAPH_NODE), Some(&1));
            assert_eq!(f.stale_count, 3);
            Ok(())
        })
        .unwrap();
    store
        .authorized_read(&ws, &owner, "read", |db, p| {
            let f = invalidation::repository_freshness_scoped(db, &ws, &repo, p.memory_scope())?;
            assert_eq!(f.by_kind.get(invalidation::MEMORY), None);
            assert_eq!(f.by_kind.get(invalidation::EMBEDDING), None);
            assert_eq!(f.by_kind.get(invalidation::GRAPH_NODE), Some(&1));
            Ok(())
        })
        .unwrap();

    let db = store.connect().unwrap();
    let cleared =
        invalidation::clear_stale_prefix(&db, &ws, invalidation::GRAPH_NODE, &format!("{repo}:"))
            .unwrap();
    assert_eq!(cleared, 1);
    assert!(
        invalidation::is_stale(
            &db,
            &ws,
            invalidation::GRAPH_NODE,
            &format!("{repo}0:other")
        )
        .unwrap()
    );
    let _ = mem_a;
}

/// M3b-DB1: `db::redact` scrubs `?password=` / `&password=` query params even
/// on malformed `postgres://` URIs, and `walk_sql` handles `E'...'` escapes,
/// nested `/* ... */` comments, and dollar quotes across all translators.
#[test]
fn db_redact_and_sql_lexer_handle_malformed_uris_c_escapes_and_dollar_quotes() {
    let malformed = "postgres://reader@:99999/db?sslmode=disable&password=top%20secret%21&foo=bar";
    let leaked = format!("connection failed for {malformed}: auth rejected top secret!");
    let scrubbed = db::redact(&leaked, malformed);
    assert!(!scrubbed.contains("top%20secret%21"), "{scrubbed}");
    assert!(!scrubbed.contains("top secret!"), "{scrubbed}");
    assert!(!scrubbed.contains(malformed), "{scrubbed}");

    // C-escape strings (`E'...'`) and nested `/* /* ... */ */` comments must not
    // have `?` placeholders, casts (`::text`), or DDL rewritten.
    let sql = "SELECT E'it\\'s ? ::text', /* outer /* ? ::int */ inner */ ?, ?2::text";
    assert_eq!(
        db::translate(sql),
        "SELECT E'it\\'s ? ::text', /* outer /* ? ::int */ inner */ $1, $2::text"
    );
    assert_eq!(
        db::sqlite_sql(sql),
        "SELECT E'it\\'s ? ::text', /* outer /* ? ::int */ inner */ ?, ?2"
    );
    // Single-quoted `'$$'` inside a CREATE TABLE default must not disable `sqlite_ddl`,
    // while real `$fn$...$fn$` bodies remain untouched.
    let ddl = "CREATE TABLE sample(id INTEGER PRIMARY KEY AUTOINCREMENT, marker TEXT DEFAULT '$$'); SELECT $fn$ CREATE TABLE ignored(x INTEGER) $fn$";
    let converted = db::sqlite_ddl(ddl);
    assert!(
        converted.contains("BIGINT GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY"),
        "{converted}"
    );
    assert!(
        converted.contains("$fn$ CREATE TABLE ignored(x INTEGER) $fn$"),
        "{converted}"
    );
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (name, data) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// M3b-DOCS1: `sheets()` rejects sparse `.xlsx` `<row r=...>` (without `<c r=...>`)
/// and `.ods` `table:number-rows-repeated` BEFORE Calamine builds dense matrices;
/// `Store::import_binary` checks forgotten tombstones before decode/insert.
#[test]
fn documents_reject_sparse_row_and_ods_repeats_and_forgotten_binary_resurrection() {
    let sparse_xlsx = zip_bytes(&[(
        "xl/worksheets/sheet1.xml",
        br#"<?xml version="1.0"?><worksheet><sheetData><row r="500000"/></sheetData></worksheet>"#,
    )]);
    assert!(documents::extract_in_process("sparse.xlsx", &sparse_xlsx).is_err());

    let omitted_c_r_cells: String = "<c><v>1</v></c>".repeat(100);
    let omitted_c_r_xml = format!(
        r#"<?xml version="1.0"?><worksheet><sheetData><row r="199999">{omitted_c_r_cells}</row></sheetData></worksheet>"#
    );
    let omitted_c_r_xlsx = zip_bytes(&[("xl/worksheets/sheet1.xml", omitted_c_r_xml.as_bytes())]);
    assert!(documents::extract_in_process("omitted_c.xlsx", &omitted_c_r_xlsx).is_err());

    let empty_rows: String = "<row/>".repeat(100_000);
    let ten_cells: String = "<c><v>1</v></c>".repeat(10);
    let omitted_row_r_xml = format!(
        r#"<?xml version="1.0"?><worksheet><sheetData>{empty_rows}<row>{ten_cells}</row></sheetData></worksheet>"#
    );
    let omitted_row_r_xlsx =
        zip_bytes(&[("xl/worksheets/sheet1.xml", omitted_row_r_xml.as_bytes())]);
    assert!(documents::extract_in_process("omitted_row.xlsx", &omitted_row_r_xlsx).is_err());

    let sparse_ods = zip_bytes(&[(
        "content.xml",
        br#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S1"><table:table-row table:number-rows-repeated="300000"><table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
    )]);
    assert!(documents::extract_in_process("sparse.ods", &sparse_ods).is_err());

    let sparse_ods_empty_col = zip_bytes(&[(
        "content.xml",
        br#"<?xml version="1.0"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell table:number-columns-repeated="500000"/><table:table-cell office:value-type="float" office:value="1"><text:p>1</text:p></table:table-cell></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#,
    )]);
    assert!(documents::extract_in_process("sparse_col.ods", &sparse_ods_empty_col).is_err());

    let (_dir, store, ws, owner, repo) = setup_store();
    let collector = store
        .grant(&ws, &owner, &json!({"role": "collector", "label": "c1"}))
        .unwrap();
    let collector_id = s(&collector, "id").to_string();
    let conn = store
        .connector_add(
            &ws,
            &owner,
            &json!({
                "repository_id": repo,
                "kind": "jsonl",
                "name": "files",
                "config": {"acl": {"workspace_readers": false, "credentials": [collector_id]}}
            }),
        )
        .unwrap();
    let conn_id = s(&conn, "id").to_string();
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"hello world binary doc");
    store
        .import_binary(
            &ws,
            &owner,
            &json!({"repository_id": repo, "connector_id": conn_id, "name": "note.txt", "source_id": "doc-1", "base64": b64}),
        )
        .unwrap();

    store
        .maintain(
            &ws,
            &owner,
            "source.forget",
            &json!({"repository_id": repo, "connector_id": conn_id, "document_ids": ["doc-1"]}),
        )
        .unwrap();

    let res = store.import_binary(
        &ws,
        &owner,
        &json!({"repository_id": repo, "connector_id": conn_id, "name": "note.txt", "source_id": "doc-1", "base64": b64}),
    );
    assert!(res.is_err(), "forgotten document must not be resurrected");
    let count: i64 = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM am_original_documents WHERE repository_id=? AND source_id=?",
                params![&repo, format!("connector:{conn_id}:doc-1")],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(count, 0);
}

/// M3b-CONN-DEL: `connector_add` rejects GitHub dot-segments (`owner/..`),
/// `deletion::rows_receipt` on `memory.delete` sets `external_pending: true`
/// when external cleanup is pending and discloses embedding cache / wiki namespaces.
#[test]
fn github_dot_segments_rejected_and_memory_delete_reports_external_pending() {
    let (_dir, store, ws, owner, repo) = setup_store();
    for bad in ["owner/..", "./repo", "-flag/repo", "owner/-repo"] {
        let err = store.connector_add(
            &ws,
            &owner,
            &json!({
                "repository_id": repo,
                "kind": "github",
                "name": "gh",
                "credential_env": "GITHUB_TOKEN",
                "config": {"repository": bad}
            }),
        );
        assert!(err.is_err(), "should reject {bad}");
    }

    store
        .transaction(|db| {
            db.execute(
                "INSERT INTO am_backends(repository_id,kind,config) VALUES(?,'qdrant',?)",
                params![
                    &repo,
                    json!({"endpoint":"http://127.0.0.1:6333","collection":"test"}).to_string()
                ],
            )?;
            db.execute(
                "INSERT INTO repo_memories(id,repository_id,kind,revision,state,title,body,data,created_at,updated_at,memory_namespace) VALUES(?,?,?,?,?,?,?,?,?,?,NULL)",
                params!["mem-del-1", &repo, "note", 1, "reviewed", "t", "b", "{}", "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"],
            )?;
            Ok(())
        })
        .unwrap();

    let deleted = store
        .project_mutate(
            &ws,
            &owner,
            "memory.delete",
            &json!({"repository_id": repo, "memory_id": "mem-del-1"}),
        )
        .unwrap();
    assert_eq!(deleted["receipt"]["external_pending"], true);
    assert_eq!(deleted["receipt"]["complete"], false);
    let not_covered = deleted["receipt"]["not_covered"].to_string();
    assert!(
        not_covered.contains("GRAPHICLE_EMBEDDING_CACHE"),
        "{not_covered}"
    );
    assert!(
        not_covered.contains(".graphicle/wiki/namespaces/"),
        "{not_covered}"
    );
}

/// M3b-AREA4: `projection::retry` authorizes admin before `resolve_credential`;
/// `work_state_write` sanitizes list names and field keys; `graph_tools::pull_request`
/// rejects invalid `github_repo`/`base`; `graph_projection::set_repo_access` cancels
/// queued/retry jobs for the revoked credential.
#[test]
fn projection_auth_work_state_sanitization_and_revoked_job_cancellation() {
    let (_dir, store, ws, owner, repo) = setup_store();
    let reader = store
        .grant(&ws, &owner, &json!({"role": "reader", "label": "r1"}))
        .unwrap();
    let reader_id = s(&reader, "id").to_string();
    let reader_token = s(&reader, "capability").to_string();

    let retry_err = projection::retry(
        &store,
        &ws,
        &reader_token,
        &json!({"cleanup_id": "nonexistent", "credential_ref": "secret:nonexistent"}),
    )
    .err()
    .unwrap();
    assert!(
        !retry_err.message.contains("credential"),
        "unauthorized caller must fail auth before resolve_credential: {}",
        retry_err.message
    );

    let secret = ["sk-", "proj-", "Zt5Yu8Ii1Oo4Pp7Aa0Ss3Dd6Ff9Gg2"].concat();
    let saved = store
        .work_state_write(
            &ws,
            &owner,
            &json!({
                "repository_id": repo,
                "list": format!("todo {secret}"),
                "fields": {format!("k_{secret}"): format!("v_{secret}")}
            }),
        )
        .unwrap();
    assert!(!saved["list"].as_str().unwrap().contains(&secret));
    let stored_fields: String = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT fields FROM am_work_state WHERE repository_id=? ORDER BY id DESC LIMIT 1",
                [&repo],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(!stored_fields.contains(&secret), "{stored_fields}");

    for bad_repo in ["owner/..", "../repo", "-evil/repo", "owner/-repo"] {
        assert!(
            graph_tools::pull_request(
                &store,
                &ws,
                &owner,
                &repo,
                "list_prs",
                &json!({"github_repo": bad_repo})
            )
            .is_err()
        );
    }
    assert!(
        graph_tools::pull_request(
            &store,
            &ws,
            &owner,
            &repo,
            "list_prs",
            &json!({"base": "--upload-pack=evil"})
        )
        .is_err()
    );

    let reader_hash = graphicle_memory::text::sha256(reader_token.as_bytes());
    let owner_hash = graphicle_memory::text::sha256(owner.as_bytes());
    store
        .transaction(|db| {
            db.execute(
                "INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,priority,max_attempts,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params!["job-revoked", &repo, "project", "ih-1", "{}", &reader_hash, "queued", 0, 3, "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"],
            )?;
            db.execute(
                "INSERT INTO am_jobs(id,repository_id,kind,input_hash,payload,principal_hash,state,priority,max_attempts,not_before,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
                params!["job-owner", &repo, "project", "ih-2", "{}", &owner_hash, "queued", 0, 3, "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z", "2026-01-01T00:00:00Z"],
            )?;
            graph_projection::set_repo_access(db, &ws, &repo, &reader_id, "revoked")
        })
        .unwrap();

    let revoked_state: String = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT state FROM am_jobs WHERE id='job-revoked'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let owner_state: String = store
        .read(|db| {
            Ok(
                db.query_row("SELECT state FROM am_jobs WHERE id='job-owner'", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap();
    assert_eq!(revoked_state, "cancelled");
    assert_eq!(owner_state, "queued");
}

/// M3b-MAINT: `project.delete` cleans matching `<data_dir>/muse-code-packs/`
/// pack/lock files for the deleted project while keeping other projects' packs.
#[test]
fn maintenance_project_delete_purges_muse_code_packs() {
    let (dir, store, ws, owner, repo) = setup_store();
    let other = store
        .register(&ws, &owner, &json!({"project_key": "keep", "name": "Keep"}))
        .unwrap();
    let other_id = s(&other, "id").to_string();

    let packs_dir = dir.path().join("muse-code-packs");
    std::fs::create_dir_all(&packs_dir).unwrap();
    let repo_sha = graphicle_memory::text::sha256(repo.as_bytes());
    let other_sha = graphicle_memory::text::sha256(other_id.as_bytes());
    let target_md = packs_dir.join(format!("{repo_sha}-1000.md"));
    let target_lock = packs_dir.join(format!("{repo_sha}-1000.lock"));
    let kept_md = packs_dir.join(format!("{other_sha}-1000.md"));
    std::fs::write(&target_md, b"# pack").unwrap();
    std::fs::write(&target_lock, b"").unwrap();
    std::fs::write(&kept_md, b"# keep").unwrap();

    let snapshot = store
        .read(|db| {
            Ok(db.query_row(
                "SELECT snapshot FROM repo_projects WHERE id=?",
                [&repo],
                |r| r.get::<_, String>(0),
            )?)
        })
        .unwrap();

    let deleted = store
        .maintain(
            &ws,
            &owner,
            "project.delete",
            &json!({"repository_id": repo, "expected_snapshot": snapshot}),
        )
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    assert!(!target_md.exists());
    assert!(!target_lock.exists());
    assert!(kept_md.exists());

    #[cfg(unix)]
    {
        let (dir2, store2, ws2, owner2, repo2) = setup_store();
        let backups = dir2.path().join("backups");
        std::fs::create_dir_all(&backups).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let sqlite = rusqlite::Connection::open(outside.path()).unwrap();
        sqlite
            .execute_batch("CREATE TABLE repo_projects(id TEXT PRIMARY KEY, workspace_id TEXT);")
            .unwrap();
        drop(sqlite);
        std::os::unix::fs::symlink(outside.path(), backups.join("sym.sqlite3")).unwrap();
        let session = graphicle_runtime::local::Session {
            workspace: ws2,
            capability: owner2,
            project: Some(repo2.clone()),
        };
        let planned = graphicle_runtime::offboard::plan(&store2, &session, &repo2).unwrap();
        let refused = planned["refused"].as_array().unwrap();
        assert!(!refused.is_empty(), "{planned}");
    }
}
