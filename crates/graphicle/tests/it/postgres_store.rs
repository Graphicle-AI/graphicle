//! A data folder's PostgreSQL store as `import-sqlite` and `restore` make
//! it. Run with `GRAPHICLE_DATABASE_URL` set; without it every test here is
//! skipped. A copy that is stopped (a kill, a reboot) never leaves a store
//! that opens empty, and only the process that creates a `postgres.json`
//! ever writes it.

use graphicle_runtime::{
    db::{Database, Origin},
    import_sqlite,
    store::Store,
};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn postgres_store() -> bool {
    if !graphicle_runtime::db::postgres_configured() {
        eprintln!("skipped: a PostgreSQL store; GRAPHICLE_DATABASE_URL is not set");
        return false;
    }
    true
}

/// A SQLite store at this program's tables, as `reviews.sqlite3` of
/// `folder` (made directly: with the URL set, `Store::open` makes a
/// PostgreSQL store).
fn sqlite_source(folder: &Path) -> PathBuf {
    std::fs::create_dir_all(folder).unwrap();
    let path = folder.join("reviews.sqlite3");
    let database = Database::sqlite(&path, true);
    graphicle_runtime::store::migrate_pool(&database).unwrap();
    path
}

fn schema_exists(store: &Store, schema: &str) -> bool {
    let count: i64 = store
        .connect()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM pg_namespace WHERE nspname=?",
            [schema],
            |r| r.get(0),
        )
        .unwrap();
    count > 0
}

/// A refusal of an unfinished store: never advice to remove the data
/// folder (the SQLite store and backups are in it), never the address.
fn assert_safe(refused: &str) {
    assert!(!refused.contains("remove the data folder"), "{refused}");
    assert!(!refused.contains("data folder and"), "{refused}");
    if let Ok(url) = std::env::var(graphicle_runtime::db::URL_ENV) {
        assert!(!refused.contains(&url), "the address is in: {refused}");
    }
}

/// A connection whose server session ended (a server restart, an
/// administrator's `pg_terminate_backend`) is dropped on an async runtime's
/// thread without a panic, and the store goes on with a new session. The
/// pool discards the closed client, and closing a synchronous client blocks
/// on its own runtime: before, that drop panicked ("Cannot start a runtime
/// from within a runtime") in every `#[tokio::test]` and handler holding
/// a connection when the server restarted.
#[tokio::test]
async fn a_connection_the_server_ended_is_dropped_on_an_async_thread() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let connection = store.connect().unwrap();
    assert!(
        connection
            .execute_batch("SELECT pg_terminate_backend(pg_backend_pid())")
            .is_err()
    );
    assert!(connection.execute_batch("SELECT 1").is_err());
    drop(connection);
    let one: i64 = store
        .connect()
        .unwrap()
        .query_row("SELECT 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(one, 1);
}

/// An empty `postgres.json` (a process stopped between creating it and
/// writing it) is refused by every opener and never filled by one: before,
/// two openers could each fill it and use a schema of their own.
/// `import-sqlite` replaces it.
#[test]
fn an_empty_store_file_is_refused_never_filled_and_replaced_by_an_import() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    let file = folder.join(graphicle_runtime::db::SCHEMA_FILE);
    std::fs::write(&file, b"").unwrap();
    let Err(refused) = Store::open(&folder) else {
        panic!("a folder with an empty postgres.json opened");
    };
    let refused = refused.to_string();
    assert!(refused.contains("is empty"), "{refused}");
    assert!(
        refused.contains(&format!("Remove only {}", file.display())),
        "{refused}"
    );
    assert!(
        refused.contains("the SQLite store and the backups"),
        "{refused}"
    );
    assert!(!refused.contains("import-sqlite"), "{refused}");
    assert_safe(&refused);
    assert!(Database::for_file(&file, true).is_err());
    assert!(Store::existing(&folder).is_err());
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 0);
    let imported = import_sqlite::import(&source, &folder).unwrap();
    assert_eq!(imported["imported"], true, "{imported}");
    let store = Store::open(&folder).unwrap();
    assert_eq!(imported["schema"], store.schema());
}

/// What a kill during `import-sqlite`'s copy leaves: the store created and
/// migrated, nothing copied. No command opens it (`serve` would have served
/// an empty store beside the intact SQLite file), and `import-sqlite` again
/// replaces it, its schema dropped. A finished store is never replaced.
#[test]
fn an_import_stopped_before_its_copy_committed_is_refused_and_replaced() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    let stopped = Store::create_postgres(&folder, Origin::Import).unwrap();
    let left = stopped.schema().to_string();
    drop(stopped);
    let Err(refused) = Store::open(&folder) else {
        panic!("an unfinished import opened");
    };
    let refused = refused.to_string();
    assert!(
        refused.contains(&format!(
            "run graphicle --data-dir {} import-sqlite again",
            folder.display()
        )),
        "{refused}"
    );
    assert!(
        refused.contains("The SQLite file is untouched"),
        "{refused}"
    );
    assert!(!refused.contains("restore"), "{refused}");
    assert_safe(&refused);
    assert!(Store::existing(&folder).is_err());
    let imported = import_sqlite::import(&source, &folder).unwrap();
    assert_eq!(imported["imported"], true, "{imported}");
    assert_ne!(imported["schema"], left.as_str());
    let store = Store::open(&folder).unwrap();
    assert!(!schema_exists(&store, &left));
    let again = import_sqlite::import(&source, &folder);
    assert!(again.is_err());
    assert_eq!(Store::open(&folder).unwrap().schema(), store.schema());
}

/// An import that is still copying holds its store's copy lock, from
/// before the schema is made until it is done: a second `import-sqlite`
/// on the folder is refused and leaves the store, its file and the SQLite
/// file as they were, instead of dropping the store under the first. The
/// first still finishes, and its store opens.
#[test]
fn an_import_refuses_to_replace_a_store_whose_copy_is_still_running() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    let file = folder.join(graphicle_runtime::db::SCHEMA_FILE);
    let running = Store::create_postgres(&folder, Origin::Import).unwrap();
    let schema = running.schema().to_string();
    let named = std::fs::read(&file).unwrap();
    let copied = std::fs::read(&source).unwrap();
    let refused = import_sqlite::import(&source, &folder).expect_err("replaced a running import");
    assert!(
        refused.to_string().contains("an import is still running"),
        "{refused}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), named);
    assert_eq!(std::fs::read(&source).unwrap(), copied);
    assert!(schema_exists(&running, &schema));
    running.finish().unwrap();
    drop(running);
    assert_eq!(Store::open(&folder).unwrap().schema(), schema);
}

/// The same for `restore`, which loads into a store made the same way: one
/// it had not finished loading is refused, with the instruction to restore
/// again; `import-sqlite` does not replace it but gives the same refusal.
/// A finished one opens.
#[test]
fn a_restore_stopped_before_its_load_committed_is_refused() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("restored");
    let stopped = Store::create_postgres(&folder, Origin::Restore).unwrap();
    let left = stopped.schema().to_string();
    drop(stopped);
    let Err(refused) = Store::open(&folder) else {
        panic!("an unfinished restore opened");
    };
    let refused = refused.to_string();
    assert!(
        refused.contains(&format!(
            "run graphicle --data-dir {} restore again with the same backup",
            folder.display()
        )),
        "{refused}"
    );
    assert!(!refused.contains("import-sqlite"), "{refused}");
    assert_safe(&refused);
    let file = folder.join(graphicle_runtime::db::SCHEMA_FILE);
    let named = std::fs::read(&file).unwrap();
    let source = sqlite_source(&dir.path().join("elsewhere"));
    let not_imported = import_sqlite::import(&source, &folder).expect_err("imported");
    assert!(
        not_imported.to_string().contains("restore again"),
        "{not_imported}"
    );
    assert_eq!(std::fs::read(&file).unwrap(), named);
    assert!(std::fs::read_to_string(&file).unwrap().contains(&left));
    // A finished store opens.
    let finished = dir.path().join("finished");
    let store = Store::create_postgres(&finished, Origin::Restore).unwrap();
    store.finish().unwrap();
    assert_eq!(Store::open(&finished).unwrap().schema(), store.schema());
}

/// A column the SQLite store has and this version does not create (one a
/// newer Graphicle added) is refused, as an unknown table is, instead of
/// being left behind; nothing is created.
#[test]
fn an_import_refuses_a_column_this_version_does_not_know() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    rusqlite::Connection::open(&source)
        .unwrap()
        .execute_batch("ALTER TABLE repo_projects ADD COLUMN later_notes TEXT")
        .unwrap();
    let refused = import_sqlite::import(&source, &folder).expect_err("imported");
    assert!(refused.to_string().contains("later_notes"), "{refused}");
    assert!(!folder.join(graphicle_runtime::db::SCHEMA_FILE).exists());
}

/// A SQLite store that a newer Graphicle needs (its `store_readers`) is
/// refused before anything is created, as opening it is.
#[test]
fn an_import_refuses_a_store_that_needs_a_newer_reader() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    rusqlite::Connection::open(&source)
        .unwrap()
        .execute_batch(
            "INSERT INTO store_readers(reason,format,version,updated_at) VALUES('later',999999,'99.0.0','2026-11-08T00:00:00.000000Z')",
        )
        .unwrap();
    let refused = import_sqlite::import(&source, &folder).expect_err("imported");
    assert!(refused.to_string().contains("99.0.0"), "{refused}");
    assert!(!folder.join(graphicle_runtime::db::SCHEMA_FILE).exists());
}

/// With the URL set, a data folder with only `reviews.sqlite3` is refused
/// until it is imported by the opens that create nothing as well, instead
/// of silently using the SQLite store.
#[test]
fn a_sqlite_only_folder_is_refused_by_read_only_opens_too() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    sqlite_source(&folder);
    assert!(Store::existing(&folder).is_err());
    let Err(refused) = graphicle_runtime::db::open_existing(&folder) else {
        panic!("a SQLite-only folder opened with the URL set");
    };
    assert!(refused.to_string().contains("import-sqlite"), "{refused}");
    assert!(Store::open(&folder).is_err());
    assert!(!folder.join(graphicle_runtime::db::SCHEMA_FILE).exists());
}

/// A store file marked unfinished in the boolean form an earlier build
/// wrote does not say which command left it: the refusal names both, each
/// of which replaces it, and `import-sqlite` does.
#[test]
fn an_unfinished_store_of_unknown_origin_names_both_commands_and_is_replaced() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    let file = folder.join(graphicle_runtime::db::SCHEMA_FILE);
    let left = format!("g_{}", &uuid::Uuid::new_v4().simple().to_string()[..24]);
    std::fs::write(
        &file,
        serde_json::to_vec(&serde_json::json!({"schema": left, "incomplete": true})).unwrap(),
    )
    .unwrap();
    let Err(refused) = Store::open(&folder) else {
        panic!("an unfinished store opened");
    };
    let refused = refused.to_string();
    let folder_shown = folder.display().to_string();
    assert!(
        refused.contains(&format!(
            "graphicle --data-dir {folder_shown} import-sqlite"
        )),
        "{refused}"
    );
    assert!(
        refused.contains(&format!(
            "graphicle --data-dir {folder_shown} restore with the same backup"
        )),
        "{refused}"
    );
    assert_safe(&refused);
    let imported = import_sqlite::import(&source, &folder).unwrap();
    assert_eq!(imported["imported"], true, "{imported}");
    assert_ne!(imported["schema"], left.as_str());
    assert_eq!(
        Store::open(&folder).unwrap().schema(),
        imported["schema"].as_str().unwrap()
    );
}

/// Importing a pre-0.1.24 SQLite store (whose `store_readers` table lacks the
/// `memory_namespaces` format-2 record) into PostgreSQL still leaves the
/// imported schema stamped with format 2 before `Store::open` runs again.
#[test]
fn sqlite_import_keeps_format_2_namespace_reader_record() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let source = sqlite_source(&folder);
    // Simulate a pre-0.1.24 SQLite store whose `store_readers` table has no
    // `memory_namespaces` entry.
    let lite = rusqlite::Connection::open(&source).unwrap();
    lite.execute(
        "DELETE FROM store_readers WHERE reason='memory_namespaces'",
        [],
    )
    .unwrap();
    drop(lite);

    let imported = import_sqlite::import(&source, &folder).unwrap();
    assert_eq!(imported["imported"], true, "{imported}");
    let db = graphicle_runtime::db::open_existing(&folder).unwrap();
    let format: i64 = db
        .query_row(
            "SELECT format FROM store_readers WHERE reason='memory_namespaces'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(format, 2);
}

/// The first start of a new version changes the tables of a large store, and
/// builds their indexes, for longer than one statement may otherwise run.
#[test]
fn a_migration_is_not_stopped_by_the_statement_timeout() {
    if !postgres_store() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("data");
    let store = Store::open(&folder).unwrap();
    let digest = |store: &Store| -> String {
        store
            .connect()
            .unwrap()
            .query_row("SELECT digest FROM store_schema WHERE id=1", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let current = digest(&store);
    // The store of another version, one statement of whose migration takes
    // longer than the second allowed below.
    store
        .connect()
        .unwrap()
        .execute_batch(
            "UPDATE store_schema SET digest='earlier';
             CREATE FUNCTION slow_step() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_sleep(2); RETURN NEW; END $$;
             CREATE TRIGGER slow_step BEFORE UPDATE ON store_schema
             FOR EACH ROW EXECUTE FUNCTION slow_step();",
        )
        .unwrap();
    let opened = std::process::Command::new(env!("CARGO_BIN_EXE_graphicle"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
        .env("GRAPHICLE_DATABASE_STATEMENT_TIMEOUT", "1")
        .arg("--data-dir")
        .arg(&folder)
        .arg("status")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&opened.stderr);
    assert!(!said.contains("statement timeout"), "{said}");
    assert_eq!(digest(&store), current, "{said}");
}
