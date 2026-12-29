//! Opening the embedding cache again, in a program of its own: the count of
//! cached statements is of one pooled connection, and tests that run beside it
//! can take or close that connection.

use graphicle_runtime::{db, embedding_cache::Cache};
use tempfile::TempDir;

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
