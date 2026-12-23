//! One source is read by its key: the project's other sources are not read
//! with it, and who may read it is decided exactly as in the listing.
use graphicle_runtime::{
    memory, params,
    store::{CREDENTIAL_ROLES, Store, repo, s},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    w: String,
    key: String,
    r: String,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Company").unwrap();
        let (w, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let repository = store
            .register(&w, &key, &json!({"name":"Notes","project_key":"notes"}))
            .unwrap();
        let r = s(&repository, "id").to_string();
        Self {
            _dir: dir,
            store,
            w,
            key,
            r,
        }
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.r);
        args
    }
    fn sync(&self, files: &[(&str, &str)]) {
        let state = self
            .store
            .project_status(&self.w, &self.key, &self.args(json!({})))
            .unwrap();
        let begin = self.store.sync_prepare(&self.w, &self.key, &self.args(json!({"expected_snapshot":state["repository"]["snapshot"],
            "manifest":files.iter().map(|(name,text)|json!({"path":name,"sha256":graphicle_memory::text::sha256(text.as_bytes()),"bytes":text.len()})).collect::<Vec<_>>()}))).unwrap();
        let upload = json!({"sync_id":begin["sync_id"],"files":files.iter().map(|(name,text)|json!({"path":name,"content":text})).collect::<Vec<_>>()});
        self.store
            .sync_upload(&self.w, &self.key, &self.args(upload))
            .unwrap();
        self.store
            .sync_commit(
                &self.w,
                &self.key,
                &self.args(json!({"sync_id":begin["sync_id"]})),
            )
            .unwrap();
    }
    /// A source holding one document, `doc:<name>`, under `acl`.
    fn source(&self, name: &str, acl: Value) -> String {
        let added = self
            .store
            .connector_add(
                &self.w,
                &self.key,
                &self.args(json!({"kind":"jsonl","name":name,"config":{"acl":acl}})),
            )
            .unwrap();
        let connector = s(&added, "id").to_string();
        self.store.import_documents(&self.w, &self.key, &self.args(json!({"connector_id":connector,
            "documents":[{"id":format!("doc:{name}"),"title":format!("About {name}"),"content":format!("The text of {name}.\nIts second line.")}]}))).unwrap();
        connector
    }
    fn read(&self, key: &str, id: &str) -> graphicle_runtime::Result<Value> {
        self.store
            .read_project_source(&self.w, key, &self.args(json!({"source_id":id})))
    }
    fn sql(&self, sql: &str, arguments: &[&str]) {
        let changed = self
            .store
            .connect()
            .unwrap()
            .execute(
                sql,
                graphicle_runtime::db::params_from_iter(arguments.iter().map(|v| v.to_string())),
            )
            .unwrap();
        assert!(changed > 0, "{sql}");
    }
}

fn everyone() -> Value {
    json!({"workspace_readers":true,"credentials":[]})
}

/// Damage to one source is that source's own: another one is still read.
#[test]
fn a_damaged_source_does_not_stop_the_read_of_another() {
    let f = Fixture::new();
    f.sync(&[("src/a.py", "a = 1\n"), ("src/b.py", "b = 2\n")]);
    let (good, bad) = (f.source("good", everyone()), f.source("bad", everyone()));
    f.sql(
        "UPDATE am_connector_docs SET content='altered' WHERE connector_id=?",
        &[&bad],
    );
    let found = f
        .read(&f.key, &format!("connector:{good}:doc:good"))
        .unwrap();
    assert_eq!(found["quote"], "The text of good.\nIts second line.");
    assert_eq!(f.read(&f.key, "file:src/a.py").unwrap()["quote"], "a = 1\n");
    let error = f
        .read(&f.key, &format!("connector:{bad}:doc:bad"))
        .unwrap_err();
    assert_eq!(error.message, "Source integrity check failed");
}

/// Every role of a workspace, every sharing policy and every state of a
/// source: what the key finds is what the listing holds, field by field.
#[test]
fn a_source_read_by_its_key_passes_the_listings_access_check() {
    let f = Fixture::new();
    f.sync(&[("src/a.py", "a = 1\n")]);
    let mut people = vec![("owner".to_string(), f.key.clone())];
    let mut named = String::new();
    for role in CREDENTIAL_ROLES {
        let granted = f
            .store
            .grant(&f.w, &f.key, &json!({"label":role,"role":role}))
            .unwrap();
        people.push((role.to_string(), s(&granted, "capability").to_string()));
        if *role == "agent" {
            named = s(&granted, "id").to_string();
        }
    }
    let nobody = json!({"workspace_readers":false,"credentials":[]});
    let one = json!({"workspace_readers":false,"credentials":[named]});
    let now = chrono::Utc::now().to_rfc3339();
    let old = "2020-01-01T00:00:00Z";
    let all: Vec<&str> = people.iter().map(|(name, _)| name.as_str()).collect();
    let mut expected: Vec<(String, Vec<&str>)> = Vec::new();
    let mut add = |name: &str, acl: &Value, readers: &[&'static str]| {
        let connector = f.source(name, acl.clone());
        let readers = if readers == ["*"] {
            all.clone()
        } else {
            readers.to_vec()
        };
        expected.push((format!("connector:{connector}:doc:{name}"), readers));
        connector
    };
    add("shared", &everyone(), &["*"]);
    add("private", &nobody, &["owner"]);
    add("named", &one, &["owner", "agent"]);
    let paused = add("paused", &everyone(), &[]);
    f.sql(
        "UPDATE am_connectors SET state='paused' WHERE id=?",
        &[&paused],
    );
    let gone = add("gone", &everyone(), &[]);
    f.sql(
        "UPDATE am_connector_docs SET present=0 WHERE connector_id=?",
        &[&gone],
    );
    let secret = add("lost-secret", &everyone(), &[]);
    f.sql(
        "UPDATE am_connectors SET credential_env='secret:none' WHERE id=?",
        &[&secret],
    );
    let account = add("lost-account", &everyone(), &[]);
    f.sql(
        "UPDATE am_connectors SET credential_env='oauth:none' WHERE id=?",
        &[&account],
    );
    for (name, at, readers) in [
        ("remote-current", now.as_str(), &["*"][..]),
        ("remote-expired", old, &[]),
    ] {
        let remote = add(name, &everyone(), readers);
        f.sql(
            "UPDATE am_connectors SET kind='github',last_sync=? WHERE id=?",
            &[at, &remote],
        );
    }
    // Provider permissions narrow the sharing policy; the agent's credential
    // holds the verified identity 42.
    f.sql(
        "INSERT INTO am_provider_identities(workspace_id,provider,external_id,credential_id,verified_at) VALUES(?,'github','42',?,?)",
        &[&f.w, &named, &now],
    );
    let user = r#"[{"type":"user","id":"42"}]"#;
    for (name, acl, principals, checked, complete, generation, readers) in [
        (
            "member",
            everyone(),
            user,
            now.as_str(),
            1_i64,
            1_i64,
            &["owner", "agent"][..],
        ),
        (
            "anyone",
            everyone(),
            r#"[{"type":"anyone"}]"#,
            &now,
            1_i64,
            1_i64,
            &["*"],
        ),
        (
            "anyone-private",
            nobody.clone(),
            r#"[{"type":"anyone"}]"#,
            &now,
            1_i64,
            1_i64,
            &["owner"],
        ),
        (
            "other-member",
            everyone(),
            r#"[{"type":"user","id":"7"}]"#,
            &now,
            1_i64,
            1_i64,
            &["owner"],
        ),
        ("incomplete", everyone(), user, &now, 0, 1, &[]),
        ("unchecked", everyone(), user, old, 1_i64, 1_i64, &[]),
        ("earlier-scan", everyone(), user, &now, 1, 0, &[]),
    ] {
        let provider = add(name, &acl, readers);
        let config = json!({"repository":"org/project","permission_mode":"provider","permission_max_age_seconds":300,"acl":acl});
        f.sql(
            "UPDATE am_connectors SET kind='github',last_sync=?,config=? WHERE id=?",
            &[&now, &config.to_string(), &provider],
        );
        f.store.connect().unwrap().execute(
            "INSERT INTO am_source_permissions(connector_id,source_id,principals,checked_at,complete,generation) VALUES(?,?,?,?,?,?)",
            params![provider, format!("doc:{name}"), principals, checked, complete, generation],
        ).unwrap();
    }
    expected.push(("file:src/a.py".to_string(), all.clone()));
    // Another project's source, and ids nothing has.
    let other = f
        .store
        .register(&f.w, &f.key, &json!({"name":"Other","project_key":"other"}))
        .unwrap();
    let elsewhere = f.source("elsewhere", everyone());
    f.sql(
        "UPDATE am_connectors SET repository_id=? WHERE id=?",
        &[s(&other, "id"), &elsewhere],
    );
    for id in [
        format!("connector:{elsewhere}:doc:elsewhere"),
        "connector:none:doc:shared".to_string(),
        "connector:none".to_string(),
        "file:src/none.py".to_string(),
        "src/a.py".to_string(),
        "".to_string(),
    ] {
        expected.push((id, vec![]));
    }

    for (name, key) in &people {
        let mut readable = BTreeSet::new();
        f.store
            .authorized_read(&f.w, key, "read", |db, p| {
                let repository = repo(db, p, &f.r)?;
                let listed = memory::documents(db, &repository, p)?;
                for (id, readers) in &expected {
                    let found = memory::document(db, &repository, p, id)?;
                    let inside = listed.iter().find(|d| s(d, "id") == id);
                    assert_eq!(found.as_ref(), inside, "{name} {id}");
                    assert_eq!(
                        found.is_some(),
                        readers.contains(&name.as_str()),
                        "{name} {id}"
                    );
                    if found.is_some() {
                        readable.insert(id.clone());
                    }
                }
                assert_eq!(listed.len(), readable.len(), "{name}");
                // The listing without text holds the same sources and states.
                let light = memory::listing(db, &repository, p)?;
                assert_eq!(memory::state(&light), memory::state(&listed), "{name}");
                for (light, whole) in light.iter().zip(&listed) {
                    assert_eq!(light["id"], whole["id"]);
                    assert_eq!(light["bytes"], s(whole, "content").len());
                }
                Ok(())
            })
            .unwrap();
        for (id, _) in &expected {
            let read = f.read(key, id);
            if readable.contains(id) {
                assert_eq!(read.unwrap()["id"], *id, "{name}");
            } else {
                assert!(read.is_err(), "{name} {id}");
            }
        }
    }
}

/// A job checks its sources at every step. It still sees a change of any
/// source or of who may read it, without reading their text.
#[test]
fn the_light_listing_changes_with_every_source_and_its_sharing() {
    let f = Fixture::new();
    f.sync(&[("src/a.py", "a = 1\n")]);
    let (first, second) = (
        f.source("first", everyone()),
        f.source("second", everyone()),
    );
    let reader = f
        .store
        .grant(&f.w, &f.key, &json!({"label":"reader","role":"reader"}))
        .unwrap();
    let state = || {
        f.store
            .authorized_read(&f.w, s(&reader, "capability"), "read", |db, p| {
                let repository = repo(db, p, &f.r)?;
                Ok(memory::state(&memory::listing(db, &repository, p)?))
            })
            .unwrap()
    };
    let mut seen = BTreeSet::from([state()]);
    f.store
        .import_documents(
            &f.w,
            &f.key,
            &f.args(json!({"connector_id":first,
        "documents":[{"id":"doc:first","title":"About first","content":"Another text."}]})),
        )
        .unwrap();
    assert!(seen.insert(state()), "changed text");
    f.store
        .connector_sharing(
            &f.w,
            &f.key,
            &f.args(
                json!({"connector_id":second,"acl":{"workspace_readers":false,"credentials":[]}}),
            ),
        )
        .unwrap();
    assert!(seen.insert(state()), "changed sharing");
}

/// The connectors of one project are found by an index, on a store of
/// thousands of projects.
#[test]
fn connectors_are_indexed_by_project() {
    let f = Fixture::new();
    let db = f.store.connect().unwrap();
    let found: i64 = if db.engine() == graphicle_runtime::db::Engine::Sqlite {
        db.query_row(
            "SELECT count(*) FROM pragma_index_list('am_connectors') WHERE name='am_connectors_project'",
            [],
            |r| r.get(0),
        )
    } else {
        db.query_row(
            "SELECT count(*) FROM pg_indexes WHERE indexname='am_connectors_project' AND schemaname=current_schema()",
            [],
            |r| r.get(0),
        )
    }
    .unwrap();
    assert_eq!(found, 1);
}
