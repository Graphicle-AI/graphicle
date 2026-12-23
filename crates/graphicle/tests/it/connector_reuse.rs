//! `connector.add` with `reuse`: callers that name one JSONL source agree on it.
use graphicle_runtime::{
    params,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::sync::Barrier;

fn project() -> (tempfile::TempDir, Store, String, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let workspace = store.create_workspace("Company").unwrap();
    let (w, key) = (
        s(&workspace, "id").to_string(),
        s(&workspace, "capability").to_string(),
    );
    let repository = store
        .register(&w, &key, &json!({"name":"Notes","project_key":"notes"}))
        .unwrap();
    let r = s(&repository, "id").to_string();
    (dir, store, w, key, r)
}

fn source(repository: &str, name: &str, reuse: bool) -> Value {
    json!({"repository_id":repository,"kind":"jsonl","name":name,"reuse":reuse,
        "config":{"acl":{"workspace_readers":true,"credentials":[]}}})
}

fn listed(store: &Store, w: &str, key: &str, r: &str) -> Vec<(String, String)> {
    store
        .connector_list(w, key, &json!({"repository_id":r}))
        .unwrap()["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (s(c, "name").to_string(), s(c, "id").to_string()))
        .collect()
}

#[test]
fn concurrent_callers_that_reuse_a_name_get_one_source() {
    let (_dir, store, w, key, r) = project();
    let start = Barrier::new(8);
    let ids: Vec<String> = std::thread::scope(|scope| {
        let callers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    let added = store
                        .connector_add(&w, &key, &source(&r, "sessions", true))
                        .unwrap();
                    s(&added, "id").to_string()
                })
            })
            .collect();
        callers.into_iter().map(|c| c.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
    assert_eq!(
        listed(&store, &w, &key, &r),
        [("sessions".to_string(), ids[0].clone())]
    );
}

#[test]
fn reuse_returns_the_oldest_source_of_the_name_and_its_state() {
    let (_dir, store, w, key, r) = project();
    let add = |name: &str, reuse: bool| {
        store
            .connector_add(&w, &key, &source(&r, name, reuse))
            .unwrap()
    };
    // Without `reuse` a name can be taken twice, as before.
    let one = s(&add("sessions", false), "id").to_string();
    let two = s(&add("sessions", false), "id").to_string();
    assert_ne!(one, two);
    let db = store.connect().unwrap();
    for (id, at) in [
        (&one, "2026-12-02T00:00:00Z"),
        (&two, "2026-12-01T00:00:00Z"),
    ] {
        db.execute(
            "UPDATE am_connectors SET created_at=? WHERE id=?",
            params![at, id],
        )
        .unwrap();
    }
    drop(db);
    let reused = add("sessions", true);
    assert_eq!(s(&reused, "id"), two);
    assert_eq!(reused["reused"], true);
    assert_eq!(reused["state"], "active");
    // The listing names the same one first.
    assert_eq!(
        listed(&store, &w, &key, &r),
        [
            ("sessions".to_string(), two.clone()),
            ("sessions".to_string(), one)
        ]
    );
    store
        .maintain(
            &w,
            &key,
            "connector.state",
            &json!({"repository_id":r,"connector_id":two,"state":"paused"}),
        )
        .unwrap();
    assert_eq!(add("sessions", true)["state"], "paused");
    // Another name, or another project, is another source.
    let notes = add("notes", true);
    assert!(notes["reused"].is_null());
    assert_ne!(s(&notes, "id"), two);
}

#[test]
fn reuse_is_refused_for_a_remote_source() {
    let (_dir, store, w, key, r) = project();
    let error = store
        .connector_add(
            &w,
            &key,
            &json!({"repository_id":r,"kind":"github","name":"Issues","reuse":true,
                "credential_env":"GRAPHICLE_FIXTURE_TOKEN",
                "config":{"repository":"org/project","acl":{"workspace_readers":true,"credentials":[]}}}),
        )
        .unwrap_err();
    assert!(error.to_string().contains("reused by name"), "{error}");
    assert!(listed(&store, &w, &key, &r).is_empty());
}

/// Sources of one name are one source to callers that look it up by name: an
/// id forgotten in one is not stored again by another, unless that one holds
/// the document itself. A source of another name is not concerned.
#[test]
fn an_id_forgotten_in_one_source_is_skipped_by_its_namesakes() {
    let (_dir, store, w, key, r) = project();
    let add = |name: &str| {
        let added = store
            .connector_add(&w, &key, &source(&r, name, false))
            .unwrap();
        s(&added, "id").to_string()
    };
    let (one, two, notes) = (add("sessions"), add("sessions"), add("notes"));
    let import = |connector: &str, id: &str, text: &str| {
        store
            .import_documents(
                &w,
                &key,
                &json!({"repository_id":r,"connector_id":connector,
                    "documents":[{"id":id,"title":"Session","content":text}]}),
            )
            .unwrap()["forgotten_skipped"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(import(&two, "a", "Held by the second source only."), 0);
    assert_eq!(import(&one, "b", "Held by both sources."), 0);
    assert_eq!(import(&two, "b", "Held by both sources."), 0);
    store
        .maintain(
            &w,
            &key,
            "source.forget",
            &json!({"repository_id":r,"connector_id":two,"document_ids":["a","b"]}),
        )
        .unwrap();
    assert_eq!(import(&one, "a", "Held by the second source only."), 1);
    assert_eq!(import(&two, "a", "Held by the second source only."), 1);
    assert_eq!(import(&one, "b", "Held by both sources, now changed."), 0);
    assert_eq!(import(&notes, "a", "Another source, another document."), 0);
}

/// `deleted_ids` hides a document and keeps its text, and the reply says so.
#[test]
fn an_import_that_deletes_says_what_becomes_of_the_text() {
    let (_dir, store, w, key, r) = project();
    let added = store
        .connector_add(&w, &key, &source(&r, "notes", false))
        .unwrap();
    let import = |documents: Value, deleted: Value| {
        store
            .import_documents(
                &w,
                &key,
                &json!({"repository_id":r,"connector_id":added["id"],
                    "documents":documents,"deleted_ids":deleted}),
            )
            .unwrap()
    };
    let first = import(
        json!([{"id":"a","title":"Note","content":"One note."}]),
        json!([]),
    );
    assert!(first.get("deleted_text").is_none(), "{first}");
    assert!(
        import(json!([]), json!(["unknown"]))
            .get("deleted_text")
            .is_none()
    );
    let reply = import(json!([]), json!(["a"]));
    assert!(
        s(&reply, "deleted_text").contains("source.forget"),
        "{reply}"
    );
}
