//! Scans of the remote connectors against a provider on this machine: what a
//! refused, missing or unreadable item does to the stored documents, how a
//! scan goes on after a failure, and what it asks the provider again.
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{Response, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use graphicle_runtime::{
    jobs::Worker,
    memory, model, params,
    store::{self, Store, s},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

/// One request the fixture provider received.
struct Asked {
    path: String,
    query: BTreeMap<String, String>,
    base: String,
}
impl Asked {
    fn q(&self, key: &str) -> &str {
        self.query.get(key).map_or("", String::as_str)
    }
}
struct Reply {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}
fn ok(value: Value) -> Reply {
    refused(200, value)
}
fn refused(status: u16, value: Value) -> Reply {
    Reply {
        status,
        headers: Vec::new(),
        body: value.to_string().into_bytes(),
    }
}
fn text(value: &str) -> Reply {
    Reply {
        status: 200,
        headers: Vec::new(),
        body: value.as_bytes().to_vec(),
    }
}
impl Reply {
    fn with(mut self, name: &'static str, value: impl ToString) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
}
fn missing() -> Reply {
    refused(404, json!({"error":"unknown fixture path"}))
}
/// Google's refusal of a request, with its reason.
fn google(status: u16, reason: &str) -> Reply {
    refused(
        status,
        json!({"error":{"code":status,"message":reason,"errors":[{"domain":"usageLimits","reason":reason,"message":reason}]}}),
    )
}

type Answer = Arc<dyn Fn(&Asked) -> Reply + Send + Sync>;
#[derive(Clone)]
struct Provider {
    base: String,
    answer: Arc<Mutex<Answer>>,
    asked: Arc<Mutex<Vec<String>>>,
}
impl Provider {
    async fn new(answer: impl Fn(&Asked) -> Reply + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            answer: Arc::new(Mutex::new(Arc::new(answer))),
            asked: Arc::new(Mutex::new(Vec::new())),
        };
        let app = Router::new().fallback(serve).with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        provider
    }
    fn becomes(&self, answer: impl Fn(&Asked) -> Reply + Send + Sync + 'static) {
        *self.answer.lock().unwrap() = Arc::new(answer);
        self.asked.lock().unwrap().clear();
    }
    /// The paths asked since the last call or change of answers.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}
async fn serve(State(provider): State<Provider>, request: Request) -> Response<Body> {
    let uri = request.uri().clone();
    let asked = Asked {
        path: uri.path().to_string(),
        query: url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .into_owned()
            .collect(),
        base: provider.base.clone(),
    };
    provider.asked.lock().unwrap().push(asked.path.clone());
    let answer = provider.answer.lock().unwrap().clone();
    let reply = answer(&asked);
    let mut response = Response::builder().status(StatusCode::from_u16(reply.status).unwrap());
    for (name, value) in reply.headers {
        response = response.header(name, value);
    }
    response.body(Body::from(reply.body)).unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    workspace: String,
    key: String,
    repository: String,
    connector: String,
    config: model::Config,
}
impl Fixture {
    fn new(kind: &str, provider: &Provider, mut settings: Value) -> Self {
        crate::edition_setup();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Connector scans").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"scans","name":"Scans"}),
            )
            .unwrap();
        let repository = s(&project, "id").to_string();
        let secret = store
            .put_credential(
                &workspace,
                &key,
                &json!({"name":"fixture","value":"fixture-only-access"}),
            )
            .unwrap();
        settings["acl"] = json!({"workspace_readers":true,"credentials":[]});
        let mut config = model::Config::default();
        config
            .connector_endpoints
            .insert(kind.to_string(), provider.base.clone());
        let added = store
            .connector_add(
                &workspace,
                &key,
                &json!({"repository_id":repository,"kind":kind,"name":kind,
                    "credential_ref":secret["credential_ref"],"config":settings}),
            )
            .unwrap();
        Self {
            _dir: dir,
            store,
            workspace,
            key,
            repository,
            connector: s(&added, "id").to_string(),
            config,
        }
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repository);
        args
    }
    async fn work(&self) {
        Worker::new(self.store.clone(), self.config.clone())
            .unwrap()
            .once()
            .await
            .unwrap();
    }
    async fn run(&self, args: Value) -> Value {
        let job = self
            .store
            .enqueue(&self.workspace, &self.key, &self.args(args), &self.config)
            .unwrap();
        self.work().await;
        self.store
            .job_status(
                &self.workspace,
                &self.key,
                &self.args(json!({"job_id":job["id"]})),
            )
            .unwrap()
    }
    async fn sync(&self) -> Value {
        self.run(json!({"kind":"connector","connector_id":self.connector}))
            .await
    }
    /// One sync that finishes its scan; its result.
    async fn synced(&self) -> Value {
        let status = self.sync().await;
        assert_eq!(status["state"], "complete", "{status}");
        assert_eq!(status["result"]["complete"], true, "{status}");
        status["result"].clone()
    }
    /// What the owner can read of the connector, by document id.
    fn readable(&self) -> BTreeMap<String, String> {
        self.documents("content")
    }
    fn documents(&self, field: &str) -> BTreeMap<String, String> {
        let prefix = format!("connector:{}:", self.connector);
        self.store
            .authorized(&self.workspace, &self.key, "read", |db, p| {
                let repository = store::repo(db, p, &self.repository)?;
                Ok(memory::documents(db, &repository, p)?
                    .iter()
                    .filter_map(|d| {
                        let id = s(d, "id").strip_prefix(&prefix)?;
                        Some((id.to_string(), s(d, field).to_string()))
                    })
                    .collect())
            })
            .unwrap()
    }
    fn connector(&self) -> Value {
        let db = self.store.connect().unwrap();
        store::one(
            &db,
            "SELECT * FROM am_connectors WHERE id=?",
            [&self.connector],
        )
        .unwrap()
        .unwrap()
    }
    fn cursor(&self) -> Value {
        self.connector()["cursor"]
            .as_str()
            .map_or(Value::Null, |v| serde_json::from_str(v).unwrap())
    }
    fn set_cursor(&self, cursor: &Value) {
        self.store
            .connect()
            .unwrap()
            .execute(
                "UPDATE am_connectors SET cursor=? WHERE id=?",
                params![cursor.to_string(), self.connector],
            )
            .unwrap();
    }
    fn skipped(&self, result: &Value) -> Vec<(String, String)> {
        result["skipped"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|item| (item["item"].to_string(), s(item, "stored_copy").to_string()))
            .collect()
    }
}

// ---- Google Drive

#[derive(Clone)]
struct File {
    id: &'static str,
    mime: &'static str,
    version: u64,
    body: Vec<u8>,
}
fn file(id: &'static str, version: u64, body: &str) -> File {
    File {
        id,
        mime: "text/plain",
        version,
        body: body.as_bytes().to_vec(),
    }
}
/// A Drive folder; `refuse` answers instead for the paths it knows.
fn drive(
    files: Vec<File>,
    refuse: impl Fn(&Asked) -> Option<Reply> + Send + Sync + 'static,
) -> impl Fn(&Asked) -> Reply + Send + Sync {
    let entry = |f: &File| {
        json!({"id":f.id,"name":format!("{}.txt",f.id),"mimeType":f.mime,"trashed":false,
            "version":f.version.to_string(),"modifiedTime":format!("2026-12-01T10:00:0{}Z",f.version),
            "webViewLink":format!("https://drive.test/{}",f.id)})
    };
    move |asked| {
        if let Some(reply) = refuse(asked) {
            return reply;
        }
        if asked.path == "/files" {
            return ok(json!({"files":files.iter().map(entry).collect::<Vec<_>>()}));
        }
        let Some(found) = files
            .iter()
            .find(|f| asked.path == format!("/files/{}", f.id))
        else {
            return missing();
        };
        if asked.q("alt") == "media" {
            return Reply {
                status: 200,
                headers: Vec::new(),
                body: found.body.clone(),
            };
        }
        ok(entry(found))
    }
}
fn download(asked: &Asked, id: &str) -> bool {
    asked.path == format!("/files/{id}") && asked.q("alt") == "media"
}

/// Google sends its rate limits as 403 with a reason in the body and no
/// header: they say nothing about access.
#[tokio::test]
async fn a_drive_rate_limit_sent_as_403_withholds_nothing() {
    for reason in ["userRateLimitExceeded", "rateLimitExceeded"] {
        let provider = Provider::new(drive(
            vec![file("a", 1, "Alpha."), file("b", 1, "Beta.")],
            |_| None,
        ))
        .await;
        let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
        f.synced().await;
        assert_eq!(f.readable().len(), 2);
        // Once on a download, once on the listing itself.
        for listing in [false, true] {
            provider.becomes(drive(
                vec![file("a", 2, "Alpha two."), file("b", 1, "Beta.")],
                move |asked| (listing || download(asked, "a")).then(|| google(403, reason)),
            ));
            let status = f.sync().await;
            assert_ne!(status["state"], "complete", "{status}");
            assert!(s(&status, "error").contains("rate limited"), "{status}");
            assert!(f.connector()["last_sync"].is_string());
            assert_eq!(f.readable()["a"], "Alpha.", "{reason}");
        }
        provider.becomes(drive(
            vec![file("a", 2, "Alpha two."), file("b", 1, "Beta.")],
            |_| None,
        ));
        f.synced().await;
        assert_eq!(f.readable()["a"], "Alpha two.");
    }
}

#[tokio::test]
async fn a_403_on_one_file_withholds_that_file_only() {
    let provider = Provider::new(drive(
        vec![file("a", 1, "Alpha."), file("b", 1, "Beta.")],
        |_| None,
    ))
    .await;
    let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
    f.synced().await;
    provider.becomes(drive(
        vec![file("a", 2, "Alpha two."), file("b", 2, "Beta two.")],
        |asked| download(asked, "a").then(|| google(403, "insufficientFilePermissions")),
    ));
    let result = f.synced().await;
    assert_eq!(f.readable(), [("b".into(), "Beta two.".into())].into());
    assert_eq!(result["skipped_count"], 1, "{result}");
    assert_eq!(f.skipped(&result)[0].1, "withheld");
    // The file's own refusal ends with it: the next scan reads it again.
    provider.becomes(drive(
        vec![file("a", 2, "Alpha two."), file("b", 2, "Beta two.")],
        |_| None,
    ));
    f.synced().await;
    assert_eq!(f.readable()["a"], "Alpha two.");
}

/// A 401, or a 403 on the listing, is the account's: everything is withheld.
#[tokio::test]
async fn a_refused_account_or_listing_withholds_the_connector() {
    for listing in [false, true] {
        let provider = Provider::new(drive(vec![file("a", 1, "Alpha.")], |_| None)).await;
        let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
        f.synced().await;
        provider.becomes(drive(vec![file("a", 2, "Alpha two.")], move |asked| {
            if listing {
                (asked.path == "/files").then(|| google(403, "insufficientFilePermissions"))
            } else {
                download(asked, "a").then(|| google(401, "authError"))
            }
        }));
        let status = f.sync().await;
        assert_ne!(status["state"], "complete", "{status}");
        assert!(f.connector()["last_sync"].is_null());
        assert!(f.readable().is_empty());
        provider.becomes(drive(vec![file("a", 2, "Alpha two.")], |_| None));
        f.synced().await;
        assert_eq!(f.readable()["a"], "Alpha two.");
    }
}

/// Every way one item can fail, in one folder. The scan ends, and what
/// happens to each stored copy follows from the failure.
#[tokio::test]
async fn a_bad_item_is_skipped_and_is_never_taken_for_deleted() {
    let folder = |version: u64| {
        vec![
            file("a", version, "Alpha."),
            file("broken", version, "Broken, first."),
            file("gone", version, "Gone, first."),
            file("latin", version, "Latin, first."),
            file("z", version, &format!("Omega {version}.")),
        ]
    };
    let provider = Provider::new(drive(folder(1), |_| None)).await;
    let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
    f.synced().await;
    assert_eq!(f.readable().len(), 5);
    let mut second = folder(2);
    second[3].body = b"Caf\xe9".to_vec();
    second.insert(
        0,
        File {
            id: "shortcut",
            mime: "application/vnd.google-apps.shortcut",
            version: 2,
            body: Vec::new(),
        },
    );
    provider.becomes(drive(second, |asked| {
        if download(asked, "broken") {
            return Some(refused(500, json!({"error":"fixture fault"})));
        }
        download(asked, "gone").then(|| google(404, "notFound"))
    }));
    let result = f.synced().await;
    let stored = f.readable();
    assert_eq!(stored["broken"], "Broken, first.", "a temporary fault");
    assert_eq!(stored["latin"], "Latin, first.", "an unreadable version");
    assert_eq!(stored["z"], "Omega 2.", "the scan went on");
    assert!(!stored.contains_key("gone"), "a 404 removes");
    assert_eq!(stored.len(), 4);
    let mut copies: Vec<String> = f.skipped(&result).into_iter().map(|(_, c)| c).collect();
    copies.sort();
    assert_eq!(copies, ["", "kept", "kept", "removed"], "{result}");
    // The kept copies are still there after a scan that reads them again.
    provider.becomes(drive(folder(3), |_| None));
    f.synced().await;
    assert_eq!(f.readable().len(), 5);
}

/// While the provider answers nothing, no scan is finished: `last_sync`
/// would vouch for documents that nobody could check.
#[tokio::test]
async fn an_outage_neither_removes_documents_nor_counts_as_a_check() {
    let ids = ["a", "b", "c", "d", "e"];
    let files = |version: u64| {
        ids.iter()
            .map(|id| file(id, version, &format!("{id} {version}.")))
            .collect::<Vec<_>>()
    };
    let provider = Provider::new(drive(files(1), |_| None)).await;
    let f = Fixture::new("gdrive", &provider, json!({"file_ids":ids}));
    f.synced().await;
    let checked = f.connector()["last_sync"].clone();
    provider.becomes(drive(files(2), |_| {
        Some(refused(503, json!({"error":"maintenance"})))
    }));
    for _ in 0..6 {
        let status = f.sync().await;
        assert_ne!(status["state"], "complete", "{status}");
    }
    assert_eq!(f.connector()["last_sync"], checked);
    assert_eq!(f.readable().len(), 5);
    provider.becomes(drive(files(2), |_| None));
    f.synced().await;
    assert!(f.readable().values().all(|text| text.ends_with("2.")));
}

/// A provider that lists its files and then answers nothing for hours: the
/// scan ends in the end, and the documents are as old as the last answer.
#[tokio::test]
async fn a_scan_that_ends_on_faults_dates_the_documents_by_the_last_answer() {
    let ids = ["a", "b", "c", "d"];
    let files = |version: u64| {
        ids.iter()
            .map(|id| file(id, version, &format!("{id} {version}.")))
            .collect::<Vec<_>>()
    };
    let provider = Provider::new(drive(files(1), |_| None)).await;
    let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
    f.synced().await;
    let broken = |asked: &Asked| {
        (asked.path != "/files").then(|| refused(500, json!({"error":"fixture fault"})))
    };
    provider.becomes(drive(files(2), broken));
    let mut failed = 0;
    let mut answered = Value::Null;
    loop {
        let status = f.sync().await;
        if status["state"] == "complete" {
            assert_eq!(status["result"]["complete"], true, "{status}");
            assert_eq!(status["result"]["skipped_count"], 4, "{status}");
            break;
        }
        failed += 1;
        assert!(failed < 10, "{status}");
        answered = f.cursor()["reached"].clone();
    }
    assert!(failed >= 3, "{failed}");
    assert_eq!(f.connector()["last_sync"], answered);
    assert!(f.readable().values().all(|text| text.ends_with("1.")));
}

/// An item that needs more requests than are left waits for the next run,
/// which starts with it.
#[tokio::test]
async fn an_item_the_budget_ran_out_on_is_read_by_the_next_run() {
    let provider = Provider::new(drive(
        vec![file("a", 1, "Alpha."), file("b", 1, "Beta.")],
        |_| None,
    ))
    .await;
    let f = Fixture::new("gdrive", &provider, json!({"file_ids":["a","b"]}));
    let run = json!({"kind":"connector","connector_id":f.connector,"max_requests":3});
    let first = f.run(run.clone()).await;
    assert_eq!(first["state"], "complete", "{first}");
    assert_eq!(first["result"]["complete"], false, "{first}");
    let second = f.run(run).await;
    assert_eq!(second["result"]["complete"], true, "{second}");
    assert_eq!(f.readable().len(), 2);
}

#[tokio::test]
async fn unchanged_drive_files_are_not_downloaded_again() {
    let files = || {
        let mut files = vec![file("a", 1, "Alpha."), file("b", 1, "Beta.")];
        files[1].mime = "application/vnd.google-apps.document";
        files
    };
    let export = |asked: &Asked| (asked.path == "/files/b/export").then(|| text("Beta."));
    let provider = Provider::new(drive(files(), export)).await;
    let f = Fixture::new("gdrive", &provider, json!({"folder_id":"root"}));
    f.synced().await;
    let checked = f.connector()["last_sync"].clone();
    provider.asked();
    let result = f.synced().await;
    assert_eq!(provider.asked(), ["/files"], "{result}");
    assert_eq!(f.readable().len(), 2);
    assert_ne!(f.connector()["last_sync"], checked);
    // A file that left the folder is removed all the same.
    provider.becomes(drive(vec![file("a", 1, "Alpha.")], |_| None));
    f.synced().await;
    assert_eq!(f.readable(), [("a".into(), "Alpha.".into())].into());
}

// ---- GitHub

fn issue(number: u64, updated: u64, comments: u64) -> Value {
    json!({"number":number,"title":format!("Issue {number}"),"body":format!("Body of issue {number}."),
        "state":"open","user":{"login":"mira"},"comments":comments,
        "created_at":"2026-12-01T10:00:00Z","updated_at":format!("2026-12-01T10:00:0{updated}Z"),
        "html_url":format!("https://github.test/org/project/issues/{number}")})
}
fn blob(bytes: &[u8]) -> Reply {
    ok(json!({"encoding":"base64","content":STANDARD.encode(bytes)}))
}

/// GitHub refuses `page` past 99 on a long list and names the next page in
/// the `Link` header, with a cursor.
fn long_issue_list(asked: &Asked) -> Reply {
    let next = |after: &str| {
        format!(
            "<{0}/repositories/7/issues?state=all&per_page=100&page=2&after={after}>; rel=\"next\", <{0}/repositories/7/issues?state=all&per_page=100&page=1>; rel=\"prev\"",
            asked.base
        )
    };
    let hundred = |from: u64| {
        ok(json!(
            (from..from + 100)
                .map(|n| issue(n, 1, 0))
                .collect::<Vec<_>>()
        ))
    };
    let listing = ["/repos/org/project/issues", "/repositories/7/issues"];
    if !listing.contains(&asked.path.as_str()) {
        return missing();
    }
    match (asked.q("after"), asked.q("page")) {
        ("second", _) => hundred(101).with("link", next("third")),
        ("third", _) => ok(json!([issue(201, 1, 0)])).with("link", "<http://x/>; rel=\"prev\""),
        (_, "1" | "99") => hundred(1).with("link", next("second")),
        _ => refused(
            422,
            json!({"message":"Pagination with the page parameter is not supported for large datasets"}),
        ),
    }
}

#[tokio::test]
async fn a_long_github_issue_list_is_followed_by_its_next_link() {
    let provider = Provider::new(long_issue_list).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","include_files":false}),
    );
    let result = f.synced().await;
    assert_eq!(result["listed_documents"], 201, "{result}");
    assert_eq!(f.readable().len(), 201);
}

/// A scan that an earlier version left at page 100 holds whole issues in its
/// cursor and a page number that GitHub refuses.
#[tokio::test]
async fn a_scan_of_an_earlier_version_goes_on_after_the_upgrade() {
    let provider = Provider::new(long_issue_list).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","include_files":false}),
    );
    // One run of one request writes a cursor with this configuration's hash.
    f.run(json!({"kind":"connector","connector_id":f.connector,"max_requests":1}))
        .await;
    let mut cursor = f.cursor();
    let old = json!({"scan_id":cursor["scan_id"],"config_hash":cursor["config_hash"],
        "items":[{"type":"issue","value":issue(301, 1, 0)},{"type":"issue","value":issue(1, 1, 0)}],
        "list_cursor":{"stage":"issues","page":100},"listed":false,"index":0});
    cursor = old;
    f.set_cursor(&cursor);
    let result = f.synced().await;
    let stored = f.readable();
    assert_eq!(stored.len(), 202, "{result}");
    assert!(stored["org/project:issue:301"].contains("Body of issue 301."));
    assert!(stored["org/project:issue:201"].contains("Body of issue 201."));
}

fn repository(files: Vec<(&'static str, &'static str, &'static [u8])>) -> impl Fn(&Asked) -> Reply {
    move |asked| match asked.path.as_str() {
        "/repos/org/project/issues" => ok(json!([issue(1, 1, 1), issue(2, 1, 0)])),
        "/repos/org/project/issues/1/comments" => {
            ok(json!([{"body":"Agreed.","user":{"login":"arun"}}]))
        }
        "/repos/org/project/git/trees/main" => {
            let tree: Vec<Value> = files
                .iter()
                .map(|(path, sha, bytes)| {
                    json!({"path":path,"type":"blob","sha":sha,"size":bytes.len()})
                })
                .collect();
            ok(json!({"sha":format!("commit-{}",files[0].1),"truncated":false,"tree":tree}))
        }
        path => files
            .iter()
            .find(|(_, sha, _)| path == format!("/repos/org/project/git/blobs/{sha}"))
            .map_or_else(missing, |(_, _, bytes)| blob(bytes)),
    }
}

#[tokio::test]
async fn unchanged_github_files_and_issues_are_not_fetched_again() {
    let provider = Provider::new(repository(vec![
        ("a.md", "a1", b"Alpha."),
        ("b.md", "b1", b"Beta."),
    ]))
    .await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","branch":"main"}),
    );
    f.synced().await;
    provider.becomes(repository(vec![
        ("a.md", "a2", b"Alpha two."),
        ("b.md", "b1", b"Beta."),
    ]));
    f.synced().await;
    assert_eq!(
        provider.asked(),
        [
            "/repos/org/project/issues",
            "/repos/org/project/git/trees/main",
            "/repos/org/project/git/blobs/a2"
        ]
    );
    let stored = f.readable();
    assert_eq!(stored["org/project:file:a.md"], "Alpha two.");
    assert_eq!(stored["org/project:file:b.md"], "Beta.");
    assert!(stored["org/project:issue:1"].contains("Agreed."));
    assert_eq!(stored.len(), 4);
    // The link of an unchanged file still names the newest commit.
    assert_eq!(
        f.documents("url")["org/project:file:b.md"],
        "https://github.com/org/project/blob/commit-a2/b.md"
    );
}

/// GitHub's secondary limit can come as a 403 without a header. A 403 of
/// any other kind on one file is about that file.
#[tokio::test]
async fn a_github_secondary_limit_is_no_refusal_of_a_file() {
    let files =
        |sha: &'static str| repository(vec![("a.md", sha, b"Alpha."), ("b.md", "b1", b"Beta.")]);
    let provider = Provider::new(files("a1")).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","branch":"main","include_issues":false}),
    );
    f.synced().await;
    let refusing = |message: &'static str| {
        let serve = files("a2");
        move |asked: &Asked| {
            if asked.path.ends_with("/a2") {
                return refused(403, json!({"message":message}))
                    .with("x-ratelimit-remaining", 4999);
            }
            serve(asked)
        }
    };
    provider.becomes(refusing("You have exceeded a secondary rate limit."));
    let status = f.sync().await;
    assert!(s(&status, "error").contains("rate limited"), "{status}");
    assert_eq!(f.readable().len(), 2);
    provider.becomes(refusing("Resource not accessible by personal access token"));
    f.synced().await;
    assert_eq!(
        f.readable().into_keys().collect::<Vec<_>>(),
        ["org/project:file:b.md"]
    );
}

#[tokio::test]
async fn a_github_file_that_is_not_text_is_skipped() {
    let provider = Provider::new(repository(vec![
        ("a.md", "a1", b"Caf\xe9"),
        ("nul.md", "n1", b"zero\0byte"),
        ("z.md", "z1", b"Omega."),
    ]))
    .await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","branch":"main","include_issues":false}),
    );
    let result = f.synced().await;
    assert_eq!(result["skipped_count"], 2, "{result}");
    assert_eq!(
        f.readable(),
        [("org/project:file:z.md".into(), "Omega.".into())].into()
    );
}

/// The text of what was listed waits outside the cursor, which is written
/// again after every document.
#[tokio::test]
async fn the_scan_cursor_holds_no_text_of_what_was_listed() {
    let provider = Provider::new(long_issue_list).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","include_files":false}),
    );
    f.run(json!({"kind":"connector","connector_id":f.connector,"max_requests":2}))
        .await;
    let cursor = f.cursor().to_string();
    assert!(cursor.contains("org/project") || cursor.contains("number"));
    assert!(!cursor.contains("Body of issue"), "{}", &cursor[..400]);
    f.synced().await;
    assert!(f.readable()["org/project:issue:150"].contains("Body of issue 150."));
    let left: i64 = f
        .store
        .connect()
        .unwrap()
        .query_row("SELECT count(*) FROM am_connector_stage", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

// ---- The scheduler

fn ago(seconds: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::seconds(seconds))
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

/// Let `seconds` pass for the connector's last job and its recorded retry.
fn wait(f: &Fixture, seconds: i64) {
    let db = f.store.connect().unwrap();
    db.execute(
        "UPDATE am_jobs SET updated_at=? WHERE kind='connector'",
        [ago(seconds)],
    )
    .unwrap();
    let mut cursor = f.cursor();
    if let Some(at) = cursor["retry_at"].as_str() {
        let at =
            chrono::DateTime::parse_from_rfc3339(at).unwrap() - chrono::Duration::seconds(seconds);
        cursor["retry_at"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true));
        f.set_cursor(&cursor);
    }
}

#[tokio::test]
async fn a_failed_scan_is_retried_after_the_wait_the_provider_reports() {
    let limited = |seconds: &'static str| {
        move |_: &Asked| refused(429, json!({"message":"slow down"})).with("retry-after", seconds)
    };
    let provider = Provider::new(limited("600")).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","branch":"main","sync_every_seconds":86400}),
    );
    assert_eq!(f.store.schedule_connectors().unwrap(), 1);
    f.work().await;
    assert_eq!(f.store.schedule_connectors().unwrap(), 0);
    wait(&f, 500);
    assert_eq!(f.store.schedule_connectors().unwrap(), 0, "too early");
    wait(&f, 200);
    assert_eq!(f.store.schedule_connectors().unwrap(), 1, "not a day later");
    let listed = f
        .store
        .connector_list(&f.workspace, &f.key, &f.args(json!({})))
        .unwrap();
    assert!(s(&listed["connectors"][0], "error").contains("rate limited"));
    // A wait longer than the interval is kept too.
    f.work().await;
    provider.becomes(repository(vec![("a.md", "a1", b"Alpha.")]));
    wait(&f, 100000);
    assert_eq!(f.store.schedule_connectors().unwrap(), 1);
    f.work().await;
    assert_eq!(f.readable().len(), 3);
    assert!(f.connector()["cursor"].is_null());
    assert_eq!(f.store.schedule_connectors().unwrap(), 0);
}

#[tokio::test]
async fn other_failures_are_retried_soon_and_then_ever_later() {
    let provider = Provider::new(|_| refused(500, json!({"message":"fault"}))).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","sync_every_seconds":3600}),
    );
    let mut waits = Vec::new();
    for _ in 0..8 {
        assert_eq!(f.store.schedule_connectors().unwrap(), 1);
        f.work().await;
        let at = chrono::DateTime::parse_from_rfc3339(s(&f.cursor(), "retry_at")).unwrap();
        let seconds = at.signed_duration_since(chrono::Utc::now()).num_seconds();
        waits.push((seconds + 30) / 60);
        wait(&f, seconds + 5);
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60]);
}

/// One issue with more comment pages than a scheduled run has requests: the
/// run after gets a larger budget, and the source is not stuck on it.
#[tokio::test]
async fn an_item_larger_than_a_scheduled_run_gets_a_larger_one() {
    let provider = Provider::new(|asked| match asked.path.as_str() {
        "/repos/org/project/issues" => ok(json!([issue(1, 1, 1), issue(2, 1, 0)])),
        "/repos/org/project/issues/1/comments" => {
            let page: u64 = asked.q("page").parse().unwrap();
            let reply = ok(json!([{"body":format!("Comment {page}."),"user":{"login":"arun"}}]));
            if page == 90 {
                return reply;
            }
            let next = format!(
                "<{}{}?page={}>; rel=\"next\"",
                asked.base,
                asked.path,
                page + 1
            );
            reply.with("link", next)
        }
        _ => missing(),
    })
    .await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","include_files":false,"sync_every_seconds":3600}),
    );
    for _ in 0..3 {
        assert_eq!(f.store.schedule_connectors().unwrap(), 1);
        f.work().await;
        wait(&f, 61);
    }
    let stored = f.readable();
    assert!(stored["org/project:issue:1"].contains("Comment 90."));
    assert_eq!(stored.len(), 2);
}

// ---- Confluence and Jira

fn atlassian(version: u64) -> impl Fn(&Asked) -> Reply {
    move |asked| {
        let version = json!({"number":version,"createdAt":format!("2026-12-01T10:00:0{version}Z"),"authorId":"a1"});
        match asked.path.as_str() {
            "/wiki/api/v2/spaces/10/pages" => ok(
                json!({"results":[{"id":"20","title":"Catering","status":"current","version":version,
                    "body":{"storage":{"value":"<p>Listed body.</p>"}}}],"_links":{}}),
            ),
            "/wiki/api/v2/pages/20" => ok(
                json!({"id":"20","title":"Catering","status":"current","version":version,
                    "body":{"storage":{"value":"<p>Mira is vegetarian.</p>"}},
                    "_links":{"webui":"/spaces/TEAM/pages/20/Catering","base":"https://team.atlassian.test/wiki"}}),
            ),
            "/rest/api/3/search/jql" => ok(
                json!({"isLast":true,"issues":[{"id":"1","key":"P-1","fields":{
                "summary":"Release","updated":version["createdAt"],"description":null}}]}),
            ),
            "/rest/api/3/issue/P-1/comment" => ok(
                json!({"total":1,"comments":[{"author":{"displayName":"Arun"},
                "body":{"type":"doc","content":[{"type":"text","text":"Checked."}]}}]}),
            ),
            _ => missing(),
        }
    }
}

#[tokio::test]
async fn unchanged_confluence_pages_and_jira_issues_are_not_fetched_again() {
    for (kind, settings, once, id) in [
        (
            "confluence",
            json!({"space_id":"10"}),
            "/wiki/api/v2/pages/20",
            "20",
        ),
        (
            "jira",
            json!({"jql":"project = P"}),
            "/rest/api/3/issue/P-1/comment",
            "P-1",
        ),
    ] {
        let provider = Provider::new(atlassian(1)).await;
        let mut settings = settings;
        settings["base_url"] = json!(provider.base);
        let f = Fixture::new(kind, &provider, settings);
        f.synced().await;
        assert!(provider.asked().iter().any(|path| path == once));
        let before = f.readable();
        assert!(before.contains_key(id));
        f.synced().await;
        assert!(!provider.asked().iter().any(|path| path == once), "{kind}");
        assert_eq!(f.readable(), before);
        provider.becomes(atlassian(2));
        f.synced().await;
        assert!(provider.asked().iter().any(|path| path == once), "{kind}");
    }
}

/// `_links.webui` is relative to the wiki, which Cloud serves under `/wiki`.
#[tokio::test]
async fn a_confluence_link_opens_the_page() {
    for (site, link) in [
        (
            Some("https://team.example.test"),
            "https://team.example.test/wiki/spaces/TEAM/pages/20/Catering",
        ),
        (
            Some("https://team.example.test/wiki/"),
            "https://team.example.test/wiki/spaces/TEAM/pages/20/Catering",
        ),
        (
            None,
            "https://team.atlassian.test/wiki/spaces/TEAM/pages/20/Catering",
        ),
    ] {
        let provider = Provider::new(atlassian(1)).await;
        let mut settings = json!({"space_id":"10","base_url":provider.base});
        if let Some(site) = site {
            settings["site_url"] = json!(site);
        }
        let f = Fixture::new("confluence", &provider, settings);
        f.synced().await;
        assert_eq!(f.documents("url")["20"], link, "{site:?}");
    }
}

// ---- Notion

fn notion(edited: String, child: bool) -> impl Fn(&Asked) -> Reply {
    move |asked| match asked.path.as_str() {
        "/pages/page" => ok(
            json!({"id":"page","url":"https://notion.test/page","last_edited_time":edited,
            "properties":{"Name":{"type":"title","title":[{"plain_text":"Runbook"}]}}}),
        ),
        "/blocks/page/children" => {
            let mut blocks = vec![json!({"id":"b","type":"paragraph","has_children":false,
                "paragraph":{"rich_text":[{"plain_text":"Use the north door."}]}})];
            if child {
                blocks.push(json!({"id":"c","type":"child_page","has_children":false,
                    "child_page":{"title":"Another page"}}));
            }
            ok(json!({"results":blocks,"has_more":false}))
        }
        _ => missing(),
    }
}

/// Notion gives the time of the last edit to the minute, and a page shows
/// the titles of other pages without being edited when they change.
#[tokio::test]
async fn an_unchanged_notion_page_is_read_again_only_when_its_date_cannot_tell() {
    for (edited, child, again) in [
        (ago(3600), false, false),
        (ago(20), false, true),
        (ago(3600), true, true),
    ] {
        let provider = Provider::new(notion(edited.clone(), child)).await;
        let f = Fixture::new("notion", &provider, json!({"page_ids":["page"]}));
        f.synced().await;
        provider.asked();
        f.synced().await;
        let blocks = provider.asked().iter().any(|p| p.starts_with("/blocks"));
        assert_eq!(blocks, again, "{edited} {child}");
        assert!(f.readable()["page"].contains("north door"));
    }
}

// ---- Slack

fn slack(asked: &Asked) -> Reply {
    match asked.path.as_str() {
        "/conversations.history" => ok(json!({"ok":true,"messages":[
            {"ts":"103.1","subtype":"channel_join","user":"U3","text":"<@U3> has joined the channel"},
            {"ts":"102.1","user":"U2","text":"Lunch is at noon."},
            {"ts":"100.1","user":"U1","text":"Ask <@U2> about the door.","reply_count":1}]})),
        "/conversations.replies" => ok(json!({"ok":true,"messages":[
            {"ts":"100.1","user":"U1","text":"Ask <@U2> about the door."},
            {"ts":"101.1","user":"U2","text":"Use the north one."}]})),
        "/users.info" => match asked.q("user") {
            "U1" => ok(
                json!({"ok":true,"user":{"id":"U1","name":"mira","profile":{"display_name":"Mira"}}}),
            ),
            "U2" => ok(
                json!({"ok":true,"user":{"id":"U2","name":"arun","profile":{"display_name":"","real_name":"Arun Rao"}}}),
            ),
            _ => ok(json!({"ok":false,"error":"user_not_found"})),
        },
        "/auth.test" => ok(json!({"ok":true,"url":"https://team.slack.test/","user_id":"U9"})),
        _ => missing(),
    }
}

#[tokio::test]
async fn slack_messages_name_their_authors_and_link_to_the_message() {
    let provider = Provider::new(slack).await;
    let f = Fixture::new("slack", &provider, json!({"channels":["C1"]}));
    f.synced().await;
    let stored = f.readable();
    assert_eq!(stored.len(), 2, "no document for a join: {stored:?}");
    let thread = &stored["C1:100.1"];
    assert!(
        thread.contains("Mira (U1): Ask @Arun Rao about the door."),
        "{thread}"
    );
    assert!(
        thread.contains("Arun Rao (U2): Use the north one."),
        "{thread}"
    );
    assert_eq!(
        f.documents("url")["C1:100.1"],
        "https://team.slack.test/archives/C1/p1001"
    );
    // Each name is asked for once.
    let asked = provider.asked();
    assert_eq!(asked.iter().filter(|p| *p == "/users.info").count(), 2);
    // A new display name does not rewrite what is stored.
    provider.becomes(|asked| {
        if asked.path == "/users.info" {
            return ok(json!({"ok":true,"user":{"name":"renamed"}}));
        }
        slack(asked)
    });
    f.synced().await;
    assert_eq!(f.readable(), stored);
}

/// A token without `users:read` keeps the member IDs, as before; so does a
/// thread that an earlier version stored and nobody changed since.
#[tokio::test]
async fn slack_ids_stay_without_the_scope_and_in_threads_already_stored() {
    let provider = Provider::new(|asked| {
        if asked.path == "/users.info" || asked.path == "/auth.test" {
            return ok(json!({"ok":false,"error":"missing_scope"}));
        }
        slack(asked)
    })
    .await;
    let f = Fixture::new("slack", &provider, json!({"channels":["C1"]}));
    f.synced().await;
    let stored = f.readable();
    assert!(stored["C1:100.1"].contains("U1: Ask <@U2> about the door."));
    // As an earlier version left it: no revision beside the text.
    let db = f.store.connect().unwrap();
    for row in store::rows(&db, "SELECT id,metadata FROM am_connector_docs", []).unwrap() {
        let mut metadata: Value = serde_json::from_str(s(&row, "metadata")).unwrap();
        metadata["provider_metadata"]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        db.execute(
            "UPDATE am_connector_docs SET metadata=? WHERE id=?",
            params![metadata.to_string(), s(&row, "id")],
        )
        .unwrap();
    }
    drop(db);
    provider.becomes(slack);
    f.synced().await;
    assert_eq!(f.readable(), stored);
}

/// A thread deleted between the listing and its own request.
#[tokio::test]
async fn a_deleted_slack_thread_does_not_stop_the_scan() {
    let provider = Provider::new(slack).await;
    let f = Fixture::new("slack", &provider, json!({"channels":["C1"]}));
    f.synced().await;
    provider.becomes(|asked| {
        if asked.path == "/conversations.replies" {
            return ok(json!({"ok":false,"error":"thread_not_found"}));
        }
        slack(asked)
    });
    f.synced().await;
    let stored = f.readable();
    assert_eq!(stored.keys().collect::<Vec<_>>(), ["C1:102.1"]);
}

// ---- Settings of a pending scan

/// `connector.observe` changes the configuration under a pending scan. That
/// scan cannot go on, and nobody could reset it by hand.
#[tokio::test]
async fn a_configuration_change_starts_the_pending_scan_again() {
    let provider = Provider::new(long_issue_list).await;
    let f = Fixture::new(
        "github",
        &provider,
        json!({"repository":"org/project","include_files":false}),
    );
    f.run(json!({"kind":"connector","connector_id":f.connector,"max_requests":1}))
        .await;
    let first = f.cursor()["scan_id"].clone();
    assert!(first.is_string());
    f.store
        .connector_schedule(
            &f.workspace,
            &f.key,
            &f.args(json!({"connector_id":f.connector,"sync_every_seconds":900})),
        )
        .unwrap();
    let mut cursor = json!({"scan_id":first,"config_hash":"of the earlier configuration",
        "items":[],"list_cursor":null,"listed":true,"index":0});
    f.set_cursor(&cursor);
    let result = f.synced().await;
    assert_eq!(result["listed_documents"], 201, "{result}");
    cursor = f.cursor();
    assert!(cursor.is_null());
}
