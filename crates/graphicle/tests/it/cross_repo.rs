//! End-to-end cross-repository import linkage: two
//! independently indexed repositories in one workspace, linked by package
//! identity, and hidden again when the principal loses read access to a
//! repository. How the PR change-impact report surfaces these links is tested
//! with the edition that serves that report.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use graphicle_runtime::{
    api::{App, router},
    jobs, model,
    store::{Store, s},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const A_PYPROJECT: &str = "[project]\nname = \"alib\"\nversion = \"1.2.0\"\n";
const A_CORE_V1: &str =
    "def process(items):\n    return [i for i in items]\n\ndef helper():\n    return 1\n";
const A_CORE_V2: &str = "def process(items):\n    total = 0\n    for i in items:\n        total += i\n    return total\n";
const B_PYPROJECT: &str =
    "[project]\nname = \"bapp\"\nversion = \"0.1.0\"\ndependencies = [\"alib>=1.0\"]\n";
const B_INGEST: &str = "from alib.core import process, helper\n\ndef ingest(rows):\n    helper()\n    return process(rows)\n";
const A_SHA1: &str = "aaa1110000000000000000000000000000000000";
const A_SHA2: &str = "aaa2220000000000000000000000000000000000";
const B_SHA1: &str = "bbb1110000000000000000000000000000000000";

fn a_files(core: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("pyproject.toml", A_PYPROJECT),
        ("alib/__init__.py", ""),
        ("alib/core.py", core),
    ]
}
fn b_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("pyproject.toml", B_PYPROJECT),
        ("bapp/__init__.py", ""),
        ("bapp/ingest.py", B_INGEST),
    ]
}

struct Fixture {
    _dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
    a: String,
    b: String,
}
impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Cross repo").unwrap();
        let workspace = s(&ws, "id").to_string();
        let key = s(&ws, "capability").to_string();
        let register = |project_key: &str, name: &str| {
            s(
                &store
                    .register(
                        &workspace,
                        &key,
                        &json!({"project_key":project_key,"name":name}),
                    )
                    .unwrap(),
                "id",
            )
            .to_string()
        };
        let a = register("alib", "Library A");
        let b = register("bapp", "Application B");
        Self {
            _dir: dir,
            store,
            workspace,
            key,
            a,
            b,
        }
    }
    fn commit(&self, repo: &str, files: &[(&str, &str)], sha: &str) {
        let args = |mut v: Value| {
            v["repository_id"] = json!(repo);
            v
        };
        let state = self
            .store
            .project_status(&self.workspace, &self.key, &args(json!({})))
            .unwrap();
        let begin = self
            .store
            .sync_prepare(
                &self.workspace,
                &self.key,
                &args(json!({
                    "expected_snapshot": state["repository"]["snapshot"],
                    "metadata": {"commit": sha},
                    "manifest": files.iter().map(|(name, text)| json!({
                        "path": name,
                        "sha256": graphicle_memory::text::sha256(text.as_bytes()),
                        "bytes": text.len(),
                    })).collect::<Vec<_>>(),
                })),
            )
            .unwrap();
        self.store
            .sync_upload(
                &self.workspace,
                &self.key,
                &args(json!({
                    "sync_id": begin["sync_id"],
                    "files": files.iter().map(|(name, text)| json!({"path": name, "content": text})).collect::<Vec<_>>(),
                })),
            )
            .unwrap();
        self.store
            .sync_commit(
                &self.workspace,
                &self.key,
                &args(json!({"sync_id": begin["sync_id"]})),
            )
            .unwrap();
    }
    /// Run every queued job: projections first (each one queues a workspace
    /// `link` job), then the link jobs they left behind. Returns
    /// `(kind, result)` in execution order.
    fn drain_jobs(&self) -> Vec<(String, Value)> {
        let mut results = Vec::new();
        while let Some(job) = self.store.lease_job().unwrap() {
            let result = match job.kind.as_str() {
                "project" => jobs::run_projection(&self.store, &job),
                "link" => jobs::run_link(&self.store, &job),
                other => panic!("unexpected job kind {other}"),
            };
            let value = result.as_ref().ok().cloned().unwrap_or(Value::Null);
            self.store.finish_job(&job, result).unwrap();
            results.push((job.kind.clone(), value));
        }
        results
    }
    fn episode(&self, repo: &str) -> String {
        let listing = self
            .store
            .graph_episodes(&self.workspace, &self.key, repo)
            .unwrap();
        s(&listing, "current_episode").to_string()
    }
    fn app(&self) -> Router {
        router(
            App::new(
                self.store.clone(),
                model::Config::default(),
                vec!["localhost".into()],
            )
            .unwrap(),
        )
    }
}

async fn call(
    app: Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("host", "localhost");
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let request = request
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[test]
fn linking_persists_edges_with_both_episodes_and_relinks_after_a_new_episode() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    let results = f.drain_jobs();
    // Two projections, then exactly one `link` job: the second projection
    // found the first one's link job still queued and replayed it.
    let kinds: Vec<&str> = results.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, vec!["project", "project", "link"], "{kinds:?}");
    assert_eq!(results[0].1["cross_repo_link"]["replayed"], false);
    assert_eq!(results[1].1["cross_repo_link"]["replayed"], true);
    assert_eq!(
        results[0].1["cross_repo_link"]["id"],
        results[1].1["cross_repo_link"]["id"]
    );
    // The link job saw both repositories and linked them.
    let link = &results[2].1;
    assert!(link["edges"].as_u64().unwrap() >= 2, "{link}");
    assert_eq!(link["repositories"], 2);

    let a1 = f.episode(&f.a);
    let b1 = f.episode(&f.b);
    let edges = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.a)
        .unwrap();
    let incoming = edges["incoming"].as_array().unwrap();
    let targets: Vec<&str> = incoming.iter().map(|e| s(e, "target_node_id")).collect();
    assert!(targets.contains(&"alib_core_process"), "{targets:?}");
    assert!(targets.contains(&"alib_core_helper"), "{targets:?}");
    for edge in incoming {
        assert_eq!(s(edge, "source_repository_id"), f.b);
        assert_eq!(s(edge, "source_episode"), b1);
        assert_eq!(s(edge, "target_episode"), a1);
        assert_eq!(s(edge, "source_node_id"), "bapp_ingest");
        assert_eq!(s(edge, "relation"), "imports");
        assert_eq!(s(edge, "confidence"), "EXTRACTED");
        assert_eq!(s(edge, "version_constraint"), ">=1.0");
        assert_eq!(s(edge, "exporter_version"), "1.2.0");
        assert_eq!(s(edge, "version_status"), "satisfied");
    }
    assert!(edges["unresolved"].as_array().unwrap().is_empty());

    // Re-running on unchanged episodes is idempotent.
    let again = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert!(
        again["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["unchanged"] == true),
        "{again}"
    );
    let count = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.a)
        .unwrap()["incoming"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(count, incoming.len());

    // A new episode of A: `helper` disappears, `process` changes.
    f.commit(&f.a, &a_files(A_CORE_V2), A_SHA2);
    f.drain_jobs();
    let a2 = f.episode(&f.a);
    assert_ne!(a1, a2);
    let edges = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.a)
        .unwrap();
    let live: Vec<&Value> = edges["incoming"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["valid_to_episode"].is_null())
        .collect();
    // The surviving symbol edge plus the module-level fallback edge that the
    // missing `helper` import leaves behind (INFERRED, to the file node).
    assert_eq!(live.len(), 2, "{edges}");
    let symbol_edges: Vec<&&Value> = live
        .iter()
        .filter(|e| s(e, "relation") == "imports")
        .collect();
    assert_eq!(symbol_edges.len(), 1);
    assert_eq!(s(symbol_edges[0], "target_node_id"), "alib_core_process");
    for edge in &live {
        assert_eq!(s(edge, "target_episode"), a2);
        assert_eq!(s(edge, "source_episode"), b1);
    }
    let module_edge = live
        .iter()
        .find(|e| s(e, "relation") == "imports_from")
        .unwrap();
    assert_eq!(s(module_edge, "target_node_id"), "alib_core");
    assert_eq!(s(module_edge, "confidence"), "INFERRED");
    // The import of the vanished symbol is now an unresolved cross import naming A.
    let unresolved = edges["unresolved"].as_array().unwrap();
    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
    assert_eq!(s(&unresolved[0], "reason"), "symbol_not_exported");
    assert_eq!(s(&unresolved[0], "symbol"), "helper");
    assert!(s(&unresolved[0], "candidates").contains(&f.a));
}

/// A credential's expiry that is not a timestamp string is refused rather
/// than stored as no expiry.
#[test]
fn a_credential_expiry_that_is_not_a_timestamp_is_refused() {
    let f = Fixture::new();
    for bad in [json!(4102444800_i64), json!(true), json!({"at": "x"})] {
        let args = json!({"role": "reader", "label": "bad", "expires_at": bad});
        assert!(
            f.store.grant(&f.workspace, &f.key, &args).is_err(),
            "{args}"
        );
    }
    let open = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role": "reader", "label": "open", "expires_at": null}),
        )
        .unwrap();
    assert!(open["expires_at"].is_null());
}

#[test]
fn repository_revocation_blocks_direct_reads_and_outgoing_links() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    f.drain_jobs();
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role":"reader","label":"restricted"}),
        )
        .unwrap();
    let token = s(&reader, "capability");
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": f.a, "credential_id": reader["id"], "state":"revoked"}),
        )
        .unwrap();

    assert!(
        f.store.graph_episodes(&f.workspace, token, &f.a).is_err(),
        "revoked repository remains directly readable"
    );
    assert!(
        f.store
            .project_read(&f.workspace, token, "files", &json!({"repository_id":f.a}))
            .is_err()
    );
    let visible = f.store.projects(&f.workspace, token).unwrap();
    assert!(visible.as_array().unwrap().iter().all(|r| r["id"] != f.a));
    let edges = f
        .store
        .graph_cross_edges(&f.workspace, token, &f.b)
        .unwrap();
    assert_eq!(
        edges["outgoing"],
        json!([]),
        "hidden exporter leaked: {edges}"
    );
    let original = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.b)
        .unwrap();
    let restricted = f.store.graph_link(&f.workspace, token).unwrap();
    assert_eq!(restricted["persisted"], false);
    assert_eq!(
        f.store
            .graph_cross_edges(&f.workspace, &f.key, &f.b)
            .unwrap(),
        original,
        "a restricted link pass overwrote shared graph evidence"
    );
    assert!(f.store.graph_episodes(&f.workspace, &f.key, &f.a).is_ok());
}

#[tokio::test]
async fn repository_revocation_is_enforced_over_http_and_mcp() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.drain_jobs();
    let reader = f
        .store
        .grant(
            &f.workspace,
            &f.key,
            &json!({"role":"reader","label":"restricted"}),
        )
        .unwrap();
    let token = s(&reader, "capability");
    f.store
        .graph_access(
            &f.workspace,
            &f.key,
            &json!({"repository_id": f.a, "credential_id":reader["id"], "state":"revoked"}),
        )
        .unwrap();
    let (status, _) = call(
        f.app(),
        "GET",
        &format!(
            "/api/workspaces/{}/repositories/{}/graph/stats",
            f.workspace, f.a
        ),
        token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = call(
        f.app(),
        "POST",
        &format!("/mcp/{}/{}", f.workspace, f.a),
        token,
        Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"graph_episodes","arguments":{}}})),
    )
    .await;
    assert!(
        status == StatusCode::FORBIDDEN
            || body["result"]["isError"] == true
            || body["error"].is_object(),
        "MCP did not enforce the revoked repository: {status} {body}"
    );
}

#[tokio::test]
async fn http_route_and_mcp_tool_expose_linking() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    f.drain_jobs();
    let (status, body) = call(
        f.app(),
        "POST",
        &format!("/api/workspaces/{}/graph/link", f.workspace),
        &f.key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["edges"].as_u64().unwrap() >= 2, "{body}");
    assert_eq!(body["repositories"].as_array().unwrap().len(), 2);

    let (status, body) = call(
        f.app(),
        "GET",
        &format!(
            "/api/workspaces/{}/repositories/{}/graph/cross_edges",
            f.workspace, f.a
        ),
        &f.key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body["incoming"].as_array().unwrap().is_empty());

    let (status, body) = call(
        f.app(),
        "POST",
        &format!("/mcp/{}/{}", f.workspace, f.a),
        &f.key,
        Some(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"graph_link"), "{names:?}");
    // Linking persists edges, so the tool is not read-only.
    let link_tool = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "graph_link")
        .unwrap();
    assert_eq!(
        link_tool["annotations"]["readOnlyHint"], false,
        "{link_tool}"
    );
    let (status, body) = call(
        f.app(),
        "POST",
        &format!("/mcp/{}/{}", f.workspace, f.a),
        &f.key,
        Some(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"graph_link","arguments":{}}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["result"]["isError"], false, "{body}");
    assert!(
        body["result"]["structuredContent"]["edges"]
            .as_u64()
            .unwrap()
            >= 2
    );
}

#[test]
fn linking_a_single_repository_workspace_is_skipped_and_records_nothing() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    let results = f.drain_jobs();
    let kinds: Vec<&str> = results.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, vec!["project", "link"], "{kinds:?}");
    let link = &results[1].1;
    assert_eq!(link["skipped"], "fewer_than_two_repositories", "{link}");
    assert_eq!(link["pairs"], 0);
    assert_eq!(link["edges"], 0);
    assert_eq!(link["repositories"], 1);
    let direct = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert_eq!(direct["skipped"], "fewer_than_two_repositories", "{direct}");
    assert_eq!(direct["pairs"], json!([]));
    assert_eq!(direct["repositories"].as_array().unwrap().len(), 1);
    let db = f.store.connect().unwrap();
    for table in ["gf_cross_edges", "gf_cross_packages", "gf_cross_unresolved"] {
        let count: i64 = db
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE workspace_id=?"),
                [&f.workspace],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "{table} must stay empty for one repository");
    }
    // Once a second repository is projected the pair links as before.
    f.commit(&f.b, &b_files(), B_SHA1);
    f.drain_jobs();
    let edges = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.a)
        .unwrap();
    assert!(edges["incoming"].as_array().unwrap().len() >= 2, "{edges}");
}

/// A `pr_scratch` copy of the library (the project an
/// earlier `graphicle pr` registered for the same checkout) no longer makes
/// the application's imports ambiguous. It is skipped while the synced
/// library exports the same package, listed with its role, and old stores
/// mark such `git:` projects when they open. Without the role the same
/// workspace leaves the imports unresolved as `ambiguous_exporters`.
#[test]
fn a_pr_scratch_copy_does_not_make_imports_ambiguous() {
    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    // The project key `graphicle pr` used: `git:` and a sha256.
    let copy = s(
        &f.store
            .register(
                &f.workspace,
                &f.key,
                &json!({"project_key":format!("git:{}", "ab".repeat(32)),"name":"alib (pr)"}),
            )
            .unwrap(),
        "id",
    )
    .to_string();
    f.commit(&copy, &a_files(A_CORE_V1), A_SHA1);
    f.drain_jobs();

    // Unmarked (a store written before PR scratch marks): the copy is a second
    // exporter of `alib`, so B's imports of it are ambiguous.
    let db = f.store.connect().unwrap();
    db.execute("DELETE FROM repo_project_roles", []).unwrap();
    let ambiguous = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert_eq!(ambiguous["edges"], 0, "{ambiguous}");
    let reasons: Vec<String> = db
        .prepare("SELECT reason FROM gf_cross_unresolved WHERE source_repository_id=? AND valid_to_episode IS NULL")
        .unwrap()
        .query_map([&f.b], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        reasons.iter().any(|r| r == "ambiguous_exporters"),
        "{reasons:?}"
    );

    // Reopening the store marks the legacy `git:` project as `pr_scratch`.
    let reopened = Store::open(f._dir.path()).unwrap();
    let projects = reopened.projects(&f.workspace, &f.key).unwrap();
    let role = |id: &str| {
        projects
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == id)
            .map(|p| p.get("role").cloned())
    };
    assert_eq!(role(&copy), Some(Some(json!("pr_scratch"))), "{projects}");
    assert_eq!(role(&f.a), Some(None), "{projects}");

    let linked = reopened.graph_link(&f.workspace, &f.key).unwrap();
    assert_eq!(linked["pr_scratch_skipped"], json!([copy]), "{linked}");
    assert!(linked["edges"].as_u64().unwrap() >= 2, "{linked}");
    let targets: Vec<String> = db
        .prepare("SELECT DISTINCT target_repository_id FROM gf_cross_edges WHERE source_repository_id=? AND valid_to_episode IS NULL")
        .unwrap()
        .query_map([&f.b], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(targets, vec![f.a.clone()], "{linked}");
    let live_ambiguous: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_cross_unresolved WHERE source_repository_id=? AND valid_to_episode IS NULL AND reason='ambiguous_exporters'",
            [&f.b],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(live_ambiguous, 0);
    let copy_live: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_cross_edges WHERE (source_repository_id=?1 OR target_repository_id=?1) AND valid_to_episode IS NULL",
            [&copy],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(copy_live, 0);
    // Nothing was deleted: the copy and its graph stay reachable.
    assert!(reopened.graph_episodes(&f.workspace, &f.key, &copy).is_ok());

    // A scratch project alone (its folder never synced) still links: B's
    // imports resolve into it while no other project exports `alib`.
    let alone = Fixture::new();
    alone.commit(&alone.b, &b_files(), B_SHA1);
    alone.commit(&alone.a, &a_files(A_CORE_V1), A_SHA1);
    alone
        .store
        .mark_pr_scratch(&alone.workspace, &alone.key, &alone.a)
        .unwrap();
    alone.drain_jobs();
    let linked = alone
        .store
        .graph_link(&alone.workspace, &alone.key)
        .unwrap();
    assert!(linked.get("pr_scratch_skipped").is_none(), "{linked}");
    assert!(linked["edges"].as_u64().unwrap() >= 2, "{linked}");
}

const C_PYPROJECT: &str =
    "[project]\nname = \"capp\"\nversion = \"0.1.0\"\ndependencies = [\"alib>=1.0\"]\n";
const C_MAIN_V1: &str =
    "from alib.core import process\n\ndef main(rows):\n    return process(rows)\n";
const C_MAIN_V2: &str = "from alib.core import process\n\ndef main(rows):\n    rows = list(rows)\n    return process(rows)\n";

fn c_files(main: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![
        ("pyproject.toml", C_PYPROJECT),
        ("capp/__init__.py", ""),
        ("capp/main.py", main),
    ]
}

/// The link tables and the state the incremental pass keeps.
const LINK_TABLES: &[&str] = &[
    "gf_cross_edges",
    "gf_cross_unresolved",
    "gf_cross_packages",
    "gf_cross_link_state",
];

/// Every row of the cross-repository link tables, live and closed, without
/// row ids and timestamps, sorted.
fn link_rows(db: &graphicle_runtime::db::Connection) -> Vec<String> {
    let mut out = Vec::new();
    for table in ["gf_cross_edges", "gf_cross_unresolved", "gf_cross_packages"] {
        let mut statement = db.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let columns: Vec<String> = statement
            .column_names()
            .iter()
            .map(|c| c.to_string())
            .collect();
        let mut rows = statement.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let mut fields = vec![table.to_string()];
            for (i, column) in columns.iter().enumerate() {
                if column == "id" || column == "created_at" {
                    continue;
                }
                let value: graphicle_runtime::db::types::Value = row.get(i).unwrap();
                fields.push(format!("{column}={value:?}"));
            }
            out.push(fields.join("|"));
        }
    }
    out.sort();
    out
}

impl Fixture {
    fn register(&self, project_key: &str, name: &str) -> String {
        s(
            &self
                .store
                .register(
                    &self.workspace,
                    &self.key,
                    &json!({"project_key":project_key,"name":name}),
                )
                .unwrap(),
            "id",
        )
        .to_string()
    }
    /// Run the queued jobs as `drain_jobs` does, checking each `link` job
    /// against a full pass: from the same rows, a full pass runs first and
    /// its rows are kept; the rows are put back, the incremental `link` job
    /// runs, and both must leave the same rows. Returns the `link` jobs'
    /// results.
    fn drain_checking_links(&self) -> Vec<Value> {
        let mut links = Vec::new();
        while let Some(job) = self.store.lease_job().unwrap() {
            let result = match job.kind.as_str() {
                "project" => jobs::run_projection(&self.store, &job),
                "link" => {
                    let db = self.store.connect().unwrap();
                    for table in LINK_TABLES {
                        db.execute_batch(&format!(
                            "DROP TABLE IF EXISTS snap_{table}; CREATE TABLE snap_{table} AS SELECT * FROM {table};"
                        ))
                        .unwrap();
                    }
                    let full = self
                        .store
                        .graph_link_full(&self.workspace, &self.key)
                        .unwrap();
                    // A full pass reuses nothing.
                    assert!(
                        full["reused"].as_array().is_none_or(Vec::is_empty),
                        "{full}"
                    );
                    let after_full = link_rows(&db);
                    for table in LINK_TABLES {
                        db.execute_batch(&format!(
                            "DELETE FROM {table}; INSERT INTO {table} SELECT * FROM snap_{table}; DROP TABLE snap_{table};"
                        ))
                        .unwrap();
                    }
                    let result = jobs::run_link(&self.store, &job);
                    assert_eq!(
                        link_rows(&db),
                        after_full,
                        "the incremental pass must leave the rows of a full pass"
                    );
                    links.push(result.as_ref().unwrap().clone());
                    result
                }
                other => panic!("unexpected job kind {other}"),
            };
            self.store.finish_job(&job, result).unwrap();
        }
        links
    }
}

/// Each `link` job relinks only the projects whose episode, or whose
/// partners' export surface, changed; the others' links are reused, and
/// every pass leaves the rows a full pass leaves (checked at every step).
#[test]
fn incremental_linking_relinks_only_changed_projects_and_matches_a_full_pass() {
    let f = Fixture::new();
    let c = f.register("capp", "Application C");
    let ids = |list: &Value| -> Vec<String> {
        let mut ids: Vec<String> = list
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    };
    let sorted = |mut list: Vec<String>| {
        list.sort();
        list
    };
    let all = sorted(vec![f.a.clone(), f.b.clone(), c.clone()]);

    // First link: nothing stored yet, every project is linked.
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    f.commit(
        &c,
        &c_files(C_MAIN_V1),
        "ccc1110000000000000000000000000000000000",
    );
    let links = f.drain_checking_links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(ids(&links[0]["relinked"]), all, "{}", links[0]);
    assert!(links[0]["edges"].as_u64().unwrap() >= 3, "{}", links[0]);

    // Nothing changed: every link is reused and every pair is unchanged.
    let again = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert_eq!(ids(&again["reused"]), all, "{again}");
    assert!(again["relinked"].as_array().unwrap().is_empty(), "{again}");
    assert!(
        again["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["unchanged"] == true),
        "{again}"
    );

    // C changes a function body: only C is linked again.
    f.commit(
        &c,
        &c_files(C_MAIN_V2),
        "ccc2220000000000000000000000000000000000",
    );
    let links = f.drain_checking_links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(ids(&links[0]["relinked"]), vec![c.clone()], "{}", links[0]);
    assert_eq!(
        ids(&links[0]["reused"]),
        sorted(vec![f.a.clone(), f.b.clone()]),
        "{}",
        links[0]
    );

    // A gains a file that exports nothing: A has a new episode with the same
    // export surface. Only A is linked again; B's and C's links into A are
    // reused and move to A's new episode.
    let mut a_readme = a_files(A_CORE_V1);
    a_readme.push(("README.md", "# alib\n"));
    f.commit(&f.a, &a_readme, A_SHA2);
    let links = f.drain_checking_links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(
        ids(&links[0]["relinked"]),
        vec![f.a.clone()],
        "{}",
        links[0]
    );
    let a2 = f.episode(&f.a);
    let incoming = f
        .store
        .graph_cross_edges(&f.workspace, &f.key, &f.a)
        .unwrap();
    let live: Vec<&Value> = incoming["incoming"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["valid_to_episode"].is_null())
        .collect();
    assert!(live.len() >= 3, "{incoming}");
    assert!(
        live.iter().all(|e| s(e, "target_episode") == a2),
        "{incoming}"
    );

    // A stops exporting `helper`: its export surface changed, so every
    // importer is linked again.
    let mut a_v2 = a_files(A_CORE_V2);
    a_v2.push(("README.md", "# alib\n"));
    f.commit(&f.a, &a_v2, "aaa3330000000000000000000000000000000000");
    let links = f.drain_checking_links();
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(ids(&links[0]["relinked"]), all, "{}", links[0]);
    assert!(
        links[0]["unresolved"].as_u64().unwrap() >= 1,
        "{}",
        links[0]
    );

    // A full pass from here changes nothing either.
    let db = f.store.connect().unwrap();
    let before = link_rows(&db);
    let full = f.store.graph_link_full(&f.workspace, &f.key).unwrap();
    assert!(
        full["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["unchanged"] == true),
        "{full}"
    );
    assert_eq!(link_rows(&db), before);
}

/// Projects that export nothing (conversation-only projects, for example)
/// gain no link state.
#[test]
fn linking_projects_that_export_nothing_stores_no_link_state() {
    let f = Fixture::new();
    let notes = |text: &'static str| vec![("notes.md", text)];
    f.commit(&f.a, &notes("# Notes A\n"), A_SHA1);
    f.commit(&f.b, &notes("# Notes B\n"), B_SHA1);
    f.drain_jobs();
    let linked = f.store.graph_link(&f.workspace, &f.key).unwrap();
    assert_eq!(linked["edges"], 0, "{linked}");
    let db = f.store.connect().unwrap();
    for table in LINK_TABLES {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table} must stay empty: {linked}");
    }
}

/// Phase 1 of `link_workspace_store` runs inside `store.read` (no write lock),
/// so a concurrent writer commits immediately without waiting or failing with
/// "database is locked". A subsequent unchanged pass takes zero write locks.
#[test]
fn link_workspace_store_releases_write_lock_during_phase_one_and_no_op_takes_zero_write_locks() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    let f = Fixture::new();
    let c = s(
        &f.store
            .register(
                &f.workspace,
                &f.key,
                &json!({"project_key": "capp", "name": "Application C"}),
            )
            .unwrap(),
        "id",
    )
    .to_string();
    let c_files = vec![
        (
            "pyproject.toml",
            "[project]\nname = \"capp\"\nversion = \"0.1.0\"\ndependencies = [\"alib>=1.0\"]\n",
        ),
        ("capp/__init__.py", ""),
        (
            "capp/main.py",
            "from alib.core import process\n\ndef main(items):\n    return process(items)\n",
        ),
    ];
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    f.commit(&c, &c_files, "ccc1110000000000000000000000000000000000");

    // Project all three repositories without running any `link` job yet.
    for repo_id in [&f.a, &f.b, &c] {
        while let Some(job) = f.store.lease_job_of_kind(repo_id, "project").unwrap() {
            let res = jobs::run_projection(&f.store, &job);
            f.store.finish_job(&job, res).unwrap();
        }
    }

    let principal_hash = graphicle_memory::text::sha256(f.key.as_bytes());
    let (in_phase1_tx, in_phase1_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let read_calls = Arc::new(AtomicUsize::new(0));
    let write_calls = Arc::new(AtomicUsize::new(0));
    let write_calls_worker = write_calls.clone();
    let store_worker = f.store.clone();
    let ws_worker = f.workspace.clone();
    let hash_worker = principal_hash.clone();

    let handle = std::thread::spawn(move || {
        graphicle_runtime::import_links::link_with_probe(
            &store_worker,
            &ws_worker,
            &hash_worker,
            &move |_db| {
                write_calls_worker.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            &move |db| {
                if read_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    // Anchor the read snapshot, then prove a concurrent writer
                    // commits immediately while Phase 1 holds that snapshot.
                    let _: i64 =
                        db.query_row("SELECT count(*) FROM gf_episodes", [], |r| r.get(0))?;
                    in_phase1_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
                Ok(())
            },
        )
    });

    in_phase1_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("import_links::link reached Phase 1");

    // Concurrent write while Phase 1 is active: must succeed immediately
    // without triggering a busy timeout or deadlock on SQLite or PostgreSQL.
    let concurrent = f
        .store
        .register(
            &f.workspace,
            &f.key,
            &json!({"project_key": "concurrent-writer", "name": "Concurrent Writer"}),
        )
        .expect("concurrent writer must not be blocked by Phase 1 of import_links::link");
    assert!(!s(&concurrent, "id").is_empty());

    release_tx.send(()).unwrap();
    let summary = handle
        .join()
        .unwrap()
        .expect("import_links::link succeeded");
    // Unprojected `concurrent-writer` did not move the linkable snapshot, so
    // the pass committed all edges cleanly without needing a requeue.
    assert!(
        summary["edges"].as_u64().unwrap_or(0) >= 3,
        "expected cross edges persisted: {summary}"
    );
    assert!(
        write_calls.load(Ordering::SeqCst) >= 3,
        "expected surface + package + per-importer commits"
    );

    // Second pass with nothing changed must execute ONLY read snapshots
    // and zero Phase 2 write transactions (`noop_calls == 0`).
    let noop_calls = Arc::new(AtomicUsize::new(0));
    let noop_counter = noop_calls.clone();
    let again = graphicle_runtime::import_links::link(
        &f.store,
        &f.workspace,
        &principal_hash,
        &move |_db| {
            noop_counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        noop_calls.load(Ordering::SeqCst),
        0,
        "no-op incremental link pass should take zero write transactions: {again}"
    );
    assert!(again["relinked"].as_array().unwrap().is_empty(), "{again}");
    assert_eq!(again["reused"].as_array().unwrap().len(), 3, "{again}");
}

/// When another writer advances a linkable repository's episode between
/// Phase 1 (`store.read`) and Phase 2 (`store.transaction`),
/// `import_links::link` detects the snapshot change, queues a follow-up
/// `link` job, and reports `"changed_during_run"` + `"followed_by"`.
#[test]
fn link_workspace_store_requeues_when_workspace_moves_between_phases() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };

    let f = Fixture::new();
    f.commit(&f.a, &a_files(A_CORE_V1), A_SHA1);
    f.commit(&f.b, &b_files(), B_SHA1);
    for repo_id in [&f.a, &f.b] {
        while let Some(job) = f.store.lease_job_of_kind(repo_id, "project").unwrap() {
            let res = jobs::run_projection(&f.store, &job);
            f.store.finish_job(&job, res).unwrap();
        }
    }
    // Clear any initial queued `link` jobs so we observe the requeued one cleanly.
    while let Some(job) = f.store.lease_job_of_kind(&f.a, "link").unwrap() {
        f.store
            .finish_job(&job, Ok(json!({"cleared": true})))
            .unwrap();
    }
    while let Some(job) = f.store.lease_job_of_kind(&f.b, "link").unwrap() {
        f.store
            .finish_job(&job, Ok(json!({"cleared": true})))
            .unwrap();
    }

    let principal_hash = graphicle_memory::text::sha256(f.key.as_bytes());
    let (in_resolve_tx, in_resolve_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let read_calls = Arc::new(AtomicUsize::new(0));
    let store_worker = f.store.clone();
    let ws_worker = f.workspace.clone();
    let hash_worker = principal_hash.clone();

    let handle = std::thread::spawn(move || {
        graphicle_runtime::import_links::link_with_probe(
            &store_worker,
            &ws_worker,
            &hash_worker,
            &|_| Ok(()),
            &move |db| {
                // Call 0 is `view()`; call 1 is `resolve()` after surfaces are
                // stored and right before `persist()` commits cross edges.
                if read_calls.fetch_add(1, Ordering::SeqCst) == 1 {
                    let _: i64 =
                        db.query_row("SELECT count(*) FROM gf_episodes", [], |r| r.get(0))?;
                    in_resolve_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                }
                Ok(())
            },
        )
    });

    in_resolve_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();

    // Advance A to a new projected episode while `resolve()` holds the older snapshot.
    f.commit(&f.a, &a_files(A_CORE_V2), A_SHA2);
    while let Some(job) = f.store.lease_job_of_kind(&f.a, "project").unwrap() {
        let res = jobs::run_projection(&f.store, &job);
        f.store.finish_job(&job, res).unwrap();
    }
    // Clear the link job queued by projection so the follow-up check proves
    // `import_links::link` itself requeues when the snapshot moved.
    while let Some(job) = f.store.lease_job_of_kind(&f.a, "link").unwrap() {
        f.store
            .finish_job(&job, Ok(json!({"cleared": true})))
            .unwrap();
    }

    release_tx.send(()).unwrap();
    let summary = handle.join().unwrap().unwrap();
    assert!(
        !summary["changed_during_run"]
            .as_array()
            .unwrap_or(&Vec::new())
            .is_empty(),
        "{summary}"
    );
    assert!(summary["followed_by"].is_string(), "{summary}");

    // Follow-up `link` job must be queued and produce links against A_CORE_V2.
    let ran = f.drain_jobs();
    let link_runs: Vec<&Value> = ran
        .iter()
        .filter(|(kind, _)| kind == "link")
        .map(|(_, v)| v)
        .collect();
    assert_eq!(link_runs.len(), 1, "{ran:?}");
    assert!(
        link_runs[0]["unresolved"].as_u64().unwrap_or(0) >= 1,
        "A_CORE_V2 dropped helper, so unresolved import must be recorded: {}",
        link_runs[0]
    );
}

/// Batched `sync_prepare` / `sync_upload` / `sync_commit` handles duplicate
/// content across multiple paths, unchanged files, updates, removals, and
/// batched chunk dependency/staleness tracking cleanly.
#[test]
fn sync_batched_handles_duplicate_content_updates_removals_and_invalidation() {
    let f = Fixture::new();
    let shared = "def same():\n    return 42\n";
    f.commit(
        &f.a,
        &[
            ("dup1.py", shared),
            ("dup2.py", shared),
            ("keep.py", "def keep():\n    return 1\n"),
            ("drop.py", "def drop_me():\n    return 0\n"),
        ],
        A_SHA1,
    );
    {
        let db = f.store.connect().unwrap();
        let head_count: i64 = db
            .query_row(
                "SELECT count(*) FROM repo_heads WHERE repository_id=?",
                [&f.a],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(head_count, 4);
        let chunk_deps: i64 = db
            .query_row(
                "SELECT count(*) FROM gf_dependencies WHERE workspace=? AND dependent_kind='chunk' AND source_kind='file'",
                [&f.workspace],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(chunk_deps, 4);
    }

    // Update dup1.py, remove drop.py, keep dup2.py and keep.py unchanged.
    f.commit(
        &f.a,
        &[
            ("dup1.py", "def same():\n    return 99\n"),
            ("dup2.py", shared),
            ("keep.py", "def keep():\n    return 1\n"),
        ],
        A_SHA2,
    );
    let db = f.store.connect().unwrap();
    let head_count: i64 = db
        .query_row(
            "SELECT count(*) FROM repo_heads WHERE repository_id=?",
            [&f.a],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(head_count, 3);
    // Chunk dependencies and stale markers for removed `drop.py` are
    // removed (0.1.29), while rebuilt `dup1.py` chunk had its stale marker cleared.
    let drop_deps: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_dependencies WHERE workspace=? AND dependent_kind='chunk' AND dependent_id LIKE ?",
            graphicle_runtime::db::params![&f.workspace, format!("{}:drop.py:%", f.a)],
            |r| r.get(0),
        )
        .unwrap();
    let drop_stale: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_stale WHERE workspace=? AND kind='chunk' AND id LIKE ?",
            graphicle_runtime::db::params![&f.workspace, format!("{}:drop.py:%", f.a)],
            |r| r.get(0),
        )
        .unwrap();
    let dup1_stale: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_stale WHERE workspace=? AND kind='chunk' AND id LIKE ?",
            graphicle_runtime::db::params![&f.workspace, format!("{}:dup1.py:%", f.a)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(drop_deps, 0);
    assert_eq!(drop_stale, 0);
    assert_eq!(dup1_stale, 0);
}

/// `graphicle sync --no-link` and `GRAPHICLE_NO_LINK_DRAIN=1` build each
/// project's code graph while leaving the workspace-wide `link` job queued for
/// a dedicated worker (`graphicle worker --once`).
#[test]
fn sync_no_link_flag_and_env_leave_link_job_queued_for_worker() {
    use std::process::{Command, Stdio};

    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    let repo_a = dir.path().join("alib");
    let repo_b = dir.path().join("bapp");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo_a.join("alib")).unwrap();
    std::fs::create_dir_all(repo_b.join("bapp")).unwrap();
    for (rel, body) in a_files(A_CORE_V1) {
        std::fs::write(repo_a.join(rel), body).unwrap();
    }
    for (rel, body) in b_files() {
        std::fs::write(repo_b.join(rel), body).unwrap();
    }

    let run = |cwd: &std::path::Path, args: &[&str], env_extra: &[(&str, &str)]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut cmd, &home);
        cmd.current_dir(cwd)
            .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GRAPHICLE_READ_ONLY")
            .env_remove("GRAPHICLE_NO_LINK_DRAIN")
            .env_remove("GRAPHICLE_NO_WORKER")
            .arg("--data-dir")
            .arg(&data)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env_extra {
            cmd.env(k, v);
        }
        let out = crate::fork_guard::spawn(&mut cmd)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(
            out.status.success(),
            "graphicle {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    // 1. CLI `--no-link` builds the code graph but leaves `link` queued.
    let out_a: Value =
        serde_json::from_str(&run(&repo_a, &["sync", ".", "--no-link", "--json"], &[])).unwrap();
    assert_eq!(out_a["graph"]["status"], "built", "{out_a}");

    // 2. Env `GRAPHICLE_NO_LINK_DRAIN=1` also leaves `link` queued without the flag.
    let out_b: Value = serde_json::from_str(&run(
        &repo_b,
        &["sync", ".", "--json"],
        &[("GRAPHICLE_NO_LINK_DRAIN", "1")],
    ))
    .unwrap();
    assert_eq!(out_b["graph"]["status"], "built", "{out_b}");

    let store = Store::open(&data).unwrap();
    {
        let db = store.connect().unwrap();
        let queued_links: i64 = db
            .query_row(
                "SELECT count(*) FROM am_jobs WHERE kind='link' AND state='queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            queued_links >= 1,
            "sync --no-link / GRAPHICLE_NO_LINK_DRAIN=1 must leave link job queued"
        );
        let live_edges: i64 = db
            .query_row(
                "SELECT count(*) FROM gf_cross_edges WHERE valid_to_episode IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(live_edges, 0, "no cross edges should be linked yet");
    }

    // 3. Dedicated worker drains the queued `link` job and populates cross edges.
    let worker_out: Value =
        serde_json::from_str(&run(&repo_b, &["worker", "--once"], &[])).unwrap();
    assert_eq!(worker_out["processed"], true, "{worker_out}");
    let db = store.connect().unwrap();
    let live_edges: i64 = db
        .query_row(
            "SELECT count(*) FROM gf_cross_edges WHERE valid_to_episode IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        live_edges >= 2,
        "worker --once should persist cross edges after draining queued link job"
    );
}

/// `graphicle serve --no-worker` and `GRAPHICLE_NO_WORKER=1` serve HTTP
/// requests without spawning background worker loops (leaving queued jobs
/// untouched for a dedicated worker).
#[test]
fn serve_no_worker_flag_and_env_do_not_drain_queued_jobs() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;
    use std::process::{Command, Stdio};

    let dir = TempDir::new().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    let repo_a = dir.path().join("alib");
    let repo_b = dir.path().join("bapp");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo_a.join("alib")).unwrap();
    std::fs::create_dir_all(repo_b.join("bapp")).unwrap();
    for (rel, body) in a_files(A_CORE_V1) {
        std::fs::write(repo_a.join(rel), body).unwrap();
    }
    for (rel, body) in b_files() {
        std::fs::write(repo_b.join(rel), body).unwrap();
    }

    for repo_dir in [&repo_a, &repo_b] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut cmd, &home);
        cmd.current_dir(repo_dir)
            .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GRAPHICLE_READ_ONLY")
            .arg("--data-dir")
            .arg(&data)
            .args(["sync", ".", "--no-link", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = crate::fork_guard::spawn(&mut cmd)
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    for (args, env_extra) in [
        (vec!["serve", "--port", "0", "--no-worker"], vec![]),
        (
            vec!["serve", "--port", "0"],
            vec![("GRAPHICLE_NO_WORKER", "1")],
        ),
    ] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_graphicle"));
        crate::child_env::home(&mut cmd, &home);
        cmd.current_dir(&repo_a)
            .env("GRAPHICLE_NO_UPDATE_NOTIFIER", "1")
            .env_remove("GRAPHICLE_READ_ONLY")
            .env_remove("GRAPHICLE_NO_WORKER")
            .arg("--data-dir")
            .arg(&data)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        for (k, v) in env_extra {
            cmd.env(k, v);
        }
        let mut child = crate::fork_guard::spawn(&mut cmd).unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut line = String::new();
        let mut ready_addr = None;
        while stderr.read_line(&mut line).unwrap() > 0 {
            if let Some(rest) = line.trim().strip_prefix("Graphicle is ready at http://") {
                ready_addr = Some(rest.to_string());
                break;
            }
            line.clear();
        }
        let addr = ready_addr.expect("serve printed ready URL");
        // Confirm HTTP server is live and answers /health.
        let mut stream = TcpStream::connect(&addr).unwrap();
        stream
            .write_all(
                format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "unexpected /health response: {response}"
        );
        // Give any mistakenly spawned worker loop a chance to run a tick, then
        // verify the queued link job stayed queued.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let _ = child.kill();
        let _ = child.wait();

        let store = Store::open(&data).unwrap();
        let db = store.connect().unwrap();
        let queued: i64 = db
            .query_row(
                "SELECT count(*) FROM am_jobs WHERE kind='link' AND state='queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(queued >= 1, "serve {:?} must not drain queued jobs", args);
    }
}
