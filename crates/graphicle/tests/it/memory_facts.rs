//! What a project holds as facts, over time: dated claims and their
//! successors, open work, observed sessions, and reviewed memory whose
//! sources go away.
use axum::{Json, Router, extract::State, routing::post};
use graphicle_runtime::{
    api::{self, App},
    db::params,
    jobs::Worker,
    model,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
    repo: String,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Facts").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let registered = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"facts","name":"Facts"}),
            )
            .unwrap();
        let f = Self {
            _dir: dir,
            store,
            workspace,
            key,
            repo: s(&registered, "id").to_string(),
        };
        f.sync(files);
        f
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.repo);
        args
    }
    fn sync(&self, files: &[(&str, &str)]) {
        let status = self
            .store
            .project_status(&self.workspace, &self.key, &self.args(json!({})))
            .unwrap();
        let manifest: Vec<_> = files
            .iter()
            .map(|(path, text)| {
                json!({"path":path,"sha256":graphicle_memory::text::sha256(text.as_bytes()),"bytes":text.len()})
            })
            .collect();
        let begun = self
            .store
            .sync_prepare(
                &self.workspace,
                &self.key,
                &self.args(json!({"manifest":manifest,"expected_snapshot":status["repository"]["snapshot"]})),
            )
            .unwrap();
        if begun["replayed"] == true {
            return;
        }
        let content: Vec<_> = files
            .iter()
            .map(|(path, text)| json!({"path":path,"content":text}))
            .collect();
        if !content.is_empty() {
            self.store
                .sync_upload(
                    &self.workspace,
                    &self.key,
                    &self.args(json!({"sync_id":begun["sync_id"],"files":content})),
                )
                .unwrap();
        }
        self.store
            .sync_commit(
                &self.workspace,
                &self.key,
                &self.args(json!({"sync_id":begun["sync_id"]})),
            )
            .unwrap();
    }
    fn memories(&self) -> Vec<Value> {
        self.store
            .project_read(
                &self.workspace,
                &self.key,
                "memories",
                &self.args(json!({"include_retired":true})),
            )
            .unwrap()
            .as_array()
            .unwrap()
            .clone()
    }
    fn memory(&self, id: &Value) -> Value {
        self.memories()
            .into_iter()
            .find(|m| m["id"] == *id)
            .unwrap()
    }
    fn draft(&self) -> Value {
        self.memories()
            .into_iter()
            .find(|m| m["state"] == "draft")
            .unwrap()
    }
    fn review(
        &self,
        memory: &Value,
        decision: &str,
        extra: Value,
    ) -> graphicle_runtime::Result<Value> {
        let mut args = self.args(
            json!({"memory_id":memory["id"],"expected_revision":memory["revision"],
            "decision":decision,"maintainer":"Reviewer","reason":"Checked the cited text"}),
        );
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        self.store.review_memory(&self.workspace, &self.key, &args)
    }
    fn prepare(&self, args: Value) -> Value {
        self.store
            .interpretation(&self.workspace, &self.key, &self.args(args), false)
            .unwrap()
    }
    /// Propose `claim` from the source `source` and return its draft.
    fn propose(&self, source: &str, claim: Value) -> Value {
        let prepared = self.prepare(json!({"source_id":source}));
        self.store
            .interpretation(
                &self.workspace,
                &self.key,
                &self.args(
                    json!({"source_id":source,"context_sha256":prepared["sha256"],"claims":[claim]}),
                ),
                true,
            )
            .unwrap();
        self.draft()
    }
    /// The active claim about `object`.
    fn active(&self, object: &str) -> Value {
        self.history(json!({}))["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["state"] == "active" && c["data"]["object"] == object)
            .cloned()
            .unwrap()
    }
    fn history(&self, args: Value) -> Value {
        self.store
            .claim_history(&self.workspace, &self.key, &self.args(args))
            .unwrap()
    }
    fn objects_at(&self, at: &str) -> Vec<String> {
        self.history(json!({"as_of":at}))["claims"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| s(&c["data"], "object").to_string())
            .collect()
    }
    fn write(&self, args: Value) -> graphicle_runtime::Result<Value> {
        self.store
            .work_state_write(&self.workspace, &self.key, &self.args(args))
    }
}

const ROOMS: &str =
    "Mira prefers quiet rooms. Mira now prefers sunny rooms. Mira prefers large rooms.";

fn claim(
    statement: &str,
    object: &str,
    action: &str,
    target: Option<&str>,
    from: Option<&str>,
    until: Option<&str>,
) -> Value {
    let basis = if from.or(until).is_some() {
        "explicit"
    } else {
        "unknown"
    };
    json!({"statement":statement,"subject":"Mira","relation":"prefers","object":object,"speaker":"user",
        "modality":"preference","conditions":[],"action":action,"target_id":target,"valid_at":from,
        "invalid_at":until,"time_basis":basis,"anchor_id":null,
        "evidence":[{"id":"file:notes.txt","quote":statement}]})
}

#[test]
fn a_claim_cannot_supersede_one_that_begins_later_or_with_it() {
    let f = Fixture::new(&[("notes.txt", ROOMS)]);
    let sunny = claim(
        "Mira now prefers sunny rooms.",
        "sunny rooms",
        "ADD",
        None,
        Some("2026-09-10T00:00:00Z"),
        None,
    );
    let draft = f.propose("file:notes.txt", sunny);
    f.review(&draft, "approve", json!({})).unwrap();
    let target = f.active("sunny rooms");
    for (statement, object, from) in [
        (
            "Mira prefers quiet rooms.",
            "quiet rooms",
            "2026-09-01T00:00:00Z",
        ),
        (
            "Mira prefers large rooms.",
            "large rooms",
            "2026-09-10T02:00:00+02:00",
        ),
    ] {
        let draft = f.propose(
            "file:notes.txt",
            claim(
                statement,
                object,
                "SUPERSEDE",
                Some(s(&target, "id")),
                Some(from),
                None,
            ),
        );
        // The reviewer reads why before trying.
        let warning = draft["data"]["warnings"][0].as_str().unwrap_or("");
        assert!(warning.contains(from), "{draft}");
        let error = f.review(&draft, "approve", json!({})).unwrap_err();
        assert!(
            error.message.contains("not after the claim it supersedes"),
            "{}",
            error.message
        );
        f.review(&draft, "reject", json!({})).unwrap();
    }
    assert_eq!(f.active("sunny rooms")["data"], target["data"]);
    assert_eq!(f.objects_at("2026-09-15T00:00:00Z"), ["sunny rooms"]);
}

/// Quiet rooms from January to March, then sunny rooms from June.
fn ended_then_superseded() -> (Fixture, Value) {
    let f = Fixture::new(&[("notes.txt", ROOMS)]);
    let draft = f.propose(
        "file:notes.txt",
        claim(
            "Mira prefers quiet rooms.",
            "quiet rooms",
            "ADD",
            None,
            Some("2026-01-01T00:00:00Z"),
            Some("2026-03-01T00:00:00Z"),
        ),
    );
    f.review(&draft, "approve", json!({})).unwrap();
    let target = f.active("quiet rooms");
    let draft = f.propose(
        "file:notes.txt",
        claim(
            "Mira now prefers sunny rooms.",
            "sunny rooms",
            "SUPERSEDE",
            Some(s(&target, "id")),
            Some("2026-06-01T00:00:00Z"),
            None,
        ),
    );
    f.review(&draft, "approve", json!({})).unwrap();
    (f, target)
}

#[test]
fn superseding_a_claim_that_had_ended_keeps_its_end() {
    let (f, _) = ended_then_superseded();
    assert_eq!(f.objects_at("2026-02-01T00:00:00Z"), ["quiet rooms"]);
    assert_eq!(f.objects_at("2026-04-15T00:00:00Z"), [] as [&str; 0]);
    assert_eq!(f.objects_at("2026-07-01T00:00:00Z"), ["sunny rooms"]);
    assert!(f.history(json!({})).get("interval_problems").is_none());
}

#[test]
fn intervals_an_earlier_version_wrote_wrong_are_reported_and_not_changed() {
    let (f, target) = ended_then_superseded();
    let successor = f.active("sunny rooms");
    for (end, problem) in [
        ("2026-06-01T00:00:00Z", "end_moved_later"),
        ("2025-12-01T00:00:00Z", "ends_before_it_starts"),
    ] {
        let db = f.store.connect().unwrap();
        let stored = || -> String {
            db.query_row(
                "SELECT data FROM am_claims WHERE id=?",
                [s(&target, "id")],
                |r| r.get(0),
            )
            .unwrap()
        };
        let mut data: Value = serde_json::from_str(&stored()).unwrap();
        data["invalid_at"] = json!(end);
        db.execute(
            "UPDATE am_claims SET data=? WHERE id=?",
            params![data.to_string(), s(&target, "id")],
        )
        .unwrap();
        let history = f.history(json!({"as_of":"2026-02-01T00:00:00Z"}));
        assert_eq!(
            history["interval_problems"],
            json!([{"claim_id":target["id"],"memory_id":target["memory_id"],"problem":problem,
                "valid_at":"2026-01-01T00:00:00Z","invalid_at":end,
                "approved_invalid_at":"2026-03-01T00:00:00Z","superseded_by":successor["id"]}]),
            "{history}"
        );
        let kept: Value = serde_json::from_str(&stored()).unwrap();
        assert_eq!(kept["invalid_at"], end);
    }
}

#[test]
fn a_todo_closes_by_its_id_and_a_reworded_name_says_that_it_closed_nothing() {
    let f = Fixture::new(&[]);
    let first = f
        .write(json!({"list":"release","fields":{"task":"Write the notes","status":"todo"}}))
        .unwrap();
    f.write(json!({"list":"release","fields":{"task":"Tag it","status":"todo"}}))
        .unwrap();
    f.write(json!({"list":"release","fields":{"task":"Write the notes","owner":"ana"}}))
        .unwrap();
    let id = first["entry_id"].as_i64().unwrap();
    // The words changed: nothing is closed, and the reply says so.
    let reworded = f
        .write(json!({"list":"release","fields":{"task":"Release notes written","status":"done"}}))
        .unwrap();
    let text = s(&reworded, "text");
    assert!(text.contains("No open item was closed"), "{text}");
    assert_eq!(reworded["closed_no_open_item"], true);
    assert!(
        text.contains("- [todo] Write the notes (owner=ana), updated ")
            && text.contains(&format!("ago (#{id})\n")),
        "{text}"
    );
    // An id of another list, or none at all, closes nothing either.
    for (list, wrong) in [("elsewhere", json!(id)), ("release", json!(id + 1_000_000))] {
        let error = f
            .write(json!({"list":list,"close_task_id":wrong}))
            .unwrap_err();
        assert!(error.message.contains("No item #"), "{}", error.message);
    }
    for (fields, message) in [
        (json!({"task":"Tag it"}), "already names the item"),
        (json!({"status":"doing"}), "\"done\" or \"dropped\""),
    ] {
        let error = f
            .write(json!({"list":"release","close_task_id":id,"fields":fields}))
            .unwrap_err();
        assert!(error.message.contains(message), "{}", error.message);
    }
    let closed = f
        .write(json!({"list":"release","close_task_id":id,"fields":{"note":"in the wiki"}}))
        .unwrap();
    assert_eq!(closed["closed_task_id"], id);
    let text = s(&closed, "text");
    assert!(!text.contains("Write the notes"), "{text}");
    assert!(text.contains("Tag it"), "{text}");
    let all = f
        .store
        .work_state_read(
            &f.workspace,
            &f.key,
            &f.args(json!({"list":"release","include_closed":true})),
        )
        .unwrap();
    assert!(
        s(&all, "text").contains(&format!(
            "- [done] Write the notes (owner=ana, note=in the wiki), updated 1 minute ago (#{id})"
        )),
        "{all}"
    );
    // Closing an item under its own name works as before.
    let tagged = f
        .write(json!({"list":"release","fields":{"task":"Tag it","status":"done"}}))
        .unwrap();
    assert!(
        s(&tagged, "text").ends_with("Nothing in it is open now."),
        "{tagged}"
    );
    assert!(tagged.get("closed_no_open_item").is_none());
    // A name that is closed already closes nothing either; a long one is cut.
    let long = "Tag it ".repeat(200);
    f.write(json!({"list":"release","fields":{"task":"Sign it","status":"todo"}}))
        .unwrap();
    for name in ["Tag it", long.as_str()] {
        let again = f
            .write(json!({"list":"release","fields":{"task":name,"status":"done"}}))
            .unwrap();
        assert_eq!(again["closed_no_open_item"], true, "{again}");
        assert!(s(&again, "text").contains("Sign it"), "{again}");
        assert!(s(&again, "text").chars().count() < 500, "{again}");
    }
}

/// A model that gives `replies` in order and keeps what it was asked.
struct Mock {
    config: model::Config,
    asked: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
type Script = (Arc<Mutex<Vec<Value>>>, Arc<Mutex<Vec<Value>>>);
async fn reply(State((replies, asked)): State<Script>, Json(request): Json<Value>) -> Json<Value> {
    asked
        .lock()
        .unwrap()
        .push(serde_json::from_str(s(&request, "input")).unwrap());
    let value = replies.lock().unwrap().remove(0);
    Json(
        json!({"status":"completed","model":"fixture","usage":{"input_tokens":50,"output_tokens":20},
        "output":[{"type":"message","content":[{"type":"output_text","text":value.to_string()}]}]}),
    )
}
async fn mock(replies: Vec<Value>) -> Mock {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/v1/responses", post(reply))
        .with_state((Arc::new(Mutex::new(replies)), asked.clone()));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let config = serde_json::from_value(json!({"default_model":"fixture","models":{"fixture":{
        "protocol":"responses","base_url":format!("http://{address}/v1"),"model":"fixture",
        "input_limit":16000,"output_limit":2048}}}))
    .unwrap();
    Mock {
        config,
        asked,
        task,
    }
}
impl Fixture {
    async fn run(&self, mock: &Mock, args: Value) -> Value {
        let job = self
            .store
            .enqueue(&self.workspace, &self.key, &self.args(args), &mock.config)
            .unwrap();
        Worker::new(self.store.clone(), mock.config.clone())
            .unwrap()
            .once()
            .await
            .unwrap();
        self.store
            .job_status(
                &self.workspace,
                &self.key,
                &self.args(json!({"job_id":job["id"]})),
            )
            .unwrap()
    }
    fn observed(&self, mock_args: Value) -> Value {
        self.store
            .authorized_read(&self.workspace, &self.key, "read", |db, p| {
                let repo = graphicle_runtime::store::repo(db, p, &self.repo)?;
                let documents = graphicle_runtime::memory::documents(db, &repo, p)?;
                graphicle_runtime::observer::status(db, &self.repo, &documents, &mock_args)
            })
            .unwrap()
    }
}

const SESSION: &str = "Conversation date: 2026-05-20\n\nuser: I adopted a cat called Luna.\nassistant: Congratulations.\n";

fn noted() -> Value {
    json!({"notes":[{"text":"User adopted a cat called Luna.","quotes":["I adopted a cat called Luna."]}]})
}

#[tokio::test]
async fn an_empty_observer_reply_is_asked_again_and_not_recorded_as_observed() {
    let f = Fixture::new(&[("session-1.txt", SESSION)]);
    let include = json!({"include":["file:session-"]});
    let args = json!({"kind":"observer_notes","include":["file:session-"],"max_calls":1});
    // One call a round. The first reply is empty, the second quotes nothing
    // that was said, the third is usable.
    let unusable = json!({"notes":[{"text":"Something else.","quotes":["never said"]}]});
    let m = mock(vec![json!({"notes":[]}), unusable, noted()]).await;
    for replies in [1, 2] {
        let round = f.run(&m, args.clone()).await;
        assert_eq!(round["state"], "complete", "{round}");
        assert_eq!(round["result"]["complete"], false, "{round}");
        assert_eq!(round["result"]["next"], "resume_observer_notes");
        assert_eq!(m.asked.lock().unwrap().len(), replies);
        let status = f.observed(include.clone());
        assert_eq!(status["current"], 0, "{status}");
        assert_eq!(status["missing"], 1, "{status}");
    }
    let last = f.run(&m, args.clone()).await;
    assert_eq!(last["result"]["complete"], true, "{last}");
    assert_eq!(last["result"]["units"]["processed_now"], 1, "{last}");
    assert_eq!(f.observed(include)["notes"], 1);
    let asked = m.asked.lock().unwrap();
    assert!(asked[0].get("correction").is_none(), "{}", asked[0]);
    // Each later ask differs, so none is answered from the model cache.
    assert_eq!(asked[1]["correction"]["replies_without_a_usable_note"], 1);
    assert_eq!(asked[2]["correction"]["replies_without_a_usable_note"], 2);
}

#[tokio::test]
async fn a_session_with_only_empty_replies_is_given_up_after_three() {
    let f = Fixture::new(&[("session-1.txt", SESSION)]);
    let empty = json!({"notes":[]});
    let m = mock(vec![empty.clone(), empty.clone(), empty.clone(), noted()]).await;
    let args = json!({"kind":"observer_notes","include":["file:session-"],"max_calls":4});
    let round = f.run(&m, args.clone()).await;
    assert_eq!(round["result"]["complete"], true, "{round}");
    assert_eq!(round["result"]["units"]["without_notes"], 1, "{round}");
    assert_eq!(round["result"]["units"]["processed_now"], 0, "{round}");
    assert_eq!(m.asked.lock().unwrap().len(), 3);
    let again = f.run(&m, args).await;
    assert_eq!(again["result"]["units"]["reused"], 1, "{again}");
    assert_eq!(m.asked.lock().unwrap().len(), 3, "no fourth ask");
}

#[tokio::test]
async fn an_empty_reply_under_a_new_recipe_keeps_the_notes_that_were_there() {
    let f = Fixture::new(&[("session-1.txt", SESSION)]);
    let empty = json!({"notes":[]});
    let m = mock(vec![noted(), empty.clone(), empty.clone(), empty]).await;
    let mut args = json!({"kind":"observer_notes","include":["file:session-"],"max_calls":4});
    f.run(&m, args.clone()).await;
    args["max_notes"] = json!(3);
    let round = f.run(&m, args).await;
    assert_eq!(round["result"]["units"]["without_notes"], 1, "{round}");
    let status = f.observed(json!({"include":["file:session-"]}));
    assert_eq!(
        (&status["current"], &status["notes"]),
        (&json!(1), &json!(1))
    );
}

#[tokio::test]
async fn sessions_with_a_date_alone_are_in_order() {
    let day = |date: &str, line: &str| format!("Conversation date: {date}\n\nuser: {line}\n");
    let files = [
        ("session-a.txt", day("2026-05-03", "Third entry here.")),
        ("session-b.txt", day("2026/05/02", "Second entry here.")),
        (
            "session-c.txt",
            day("2026-05-01T10:00:00.250", "First entry here."),
        ),
        (
            "session-d.txt",
            day("2026-05-04T01:00:00+09:00", "Fourth entry here."),
        ),
    ];
    let named: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let f = Fixture::new(&named);
    let line = |text: &str| json!({"notes":[{"text":text,"quotes":[text]}]});
    // Asked in date order.
    let m = mock(vec![
        line("First entry here."),
        line("Second entry here."),
        line("Third entry here."),
        line("Fourth entry here."),
    ])
    .await;
    let round = f
        .run(
            &m,
            json!({"kind":"observer_notes","include":["file:session-"]}),
        )
        .await;
    assert_eq!(round["result"]["units"]["processed_now"], 4, "{round}");
    let read = || -> Vec<String> {
        f.store
            .authorized_read(&f.workspace, &f.key, "read", |db, p| {
                let repo = graphicle_runtime::store::repo(db, p, &f.repo)?;
                let documents = graphicle_runtime::memory::documents(db, &repo, p)?;
                graphicle_runtime::observer::notes_for(db, &f.repo, &documents)
            })
            .unwrap()
            .iter()
            .map(|note| s(note, "text").split(' ').next().unwrap().to_string())
            .collect()
    };
    assert_eq!(read(), ["First", "Second", "Third", "Fourth"]);
    // Notes written when such dates gave no order are in order as well.
    f.store
        .connect()
        .unwrap()
        .execute("UPDATE am_observer_notes SET source_order=''", [])
        .unwrap();
    assert_eq!(read(), ["First", "Second", "Third", "Fourth"]);
}

impl Fixture {
    /// A JSONL connector with the observation policy `observe`.
    fn connector(&self, observe: Value) -> String {
        let added = self
            .store
            .connector_add(
                &self.workspace,
                &self.key,
                &self.args(json!({"kind":"jsonl","name":"Sessions","config":{
                    "acl":{"workspace_readers":true,"credentials":[]},"observe":observe}})),
            )
            .unwrap();
        s(&added, "id").to_string()
    }
    fn import(&self, mock: &Mock, connector: &str, sessions: std::ops::Range<usize>) -> Value {
        let documents: Vec<Value> = sessions
            .map(|i| {
                json!({"id":format!("s{i}"),"title":format!("Session {i}"),
                    "content":format!("Conversation date: 2026-05-{:02}\n\nuser: Entry number {i}.\n", i + 1)})
            })
            .collect();
        self.store
            .import_documents(
                &self.workspace,
                &self.key,
                &self.args(json!({"connector_id":connector,"mode":"delta","documents":documents})),
            )
            .unwrap();
        self.decide(mock, connector)
    }
    fn decide(&self, mock: &Mock, connector: &str) -> Value {
        self.store
            .auto_observe(&mock.config, Some(connector))
            .unwrap()
            .remove(0)
    }
    async fn drain(&self, mock: &Mock) {
        let worker = Worker::new(self.store.clone(), mock.config.clone()).unwrap();
        for _ in 0..50 {
            if !worker.once().await.unwrap() {
                return;
            }
        }
        panic!("the rounds did not settle");
    }
}

#[tokio::test]
async fn automatic_observation_says_what_is_left_and_the_next_import_goes_on() {
    let f = Fixture::new(&[]);
    let entry =
        |_| json!({"notes":[{"text":"User wrote an entry.","quotes":["user: Entry number"]}]});
    let m = mock((0..8).map(entry).collect()).await;
    let policy = json!({"threshold_tokens":1,"max_calls":1,"max_rounds":2});
    let connector = f.connector(policy);
    let queued = f.import(&m, &connector, 0..5);
    assert_eq!(queued["queued"], true, "{queued}");
    assert_eq!(queued["unobserved_sources"], 5, "{queued}");
    // Two rounds of one call each: three sessions wait for the next import.
    assert_eq!(queued["left_for_next_import_at_least"], 3, "{queued}");
    f.drain(&m).await;
    assert_eq!(m.asked.lock().unwrap().len(), 2);
    let stopped = f.decide(&m, &connector);
    assert_eq!(stopped["queued"], false, "{stopped}");
    assert_eq!(stopped["unobserved_sources"], 3, "{stopped}");
    assert!(
        s(&stopped, "next").starts_with("3 sources are still unobserved"),
        "{stopped}"
    );
    // What is left was started already: the next import goes on with it
    // although it is now below the threshold, and within the same limits.
    f.store
        .connector_observe(
            &f.workspace,
            &f.key,
            &f.args(json!({"connector_id":connector,"observe":{"threshold_tokens":1_000_000,"max_calls":1,"max_rounds":2}})),
        )
        .unwrap();
    let next = f.import(&m, &connector, 5..6);
    assert_eq!(next["queued"], true, "{next}");
    f.drain(&m).await;
    assert_eq!(m.asked.lock().unwrap().len(), 4);
    let next = f.import(&m, &connector, 6..7);
    assert_eq!(next["queued"], true, "{next}");
    assert!(next.get("left_for_next_import_at_least").is_some());
    f.drain(&m).await;
    assert_eq!(f.decide(&m, &connector)["unobserved_sources"], 1);
    // With what was left gone, a small import waits for the threshold again.
    f.store
        .import_documents(
            &f.workspace,
            &f.key,
            &f.args(
                json!({"connector_id":connector,"mode":"delta","documents":[],
                "deleted_ids":(0..7).map(|i| format!("s{i}")).collect::<Vec<_>>()}),
            ),
        )
        .unwrap();
    let small = f.import(&m, &connector, 7..8);
    assert_eq!(small["queued"], false, "{small}");
    assert_eq!(small["reason"], "below threshold", "{small}");
}

#[test]
fn a_new_session_is_offered_the_claims_of_earlier_ones_to_revise() {
    let f = Fixture::new(&[
        (
            "notes.txt",
            "Mira prefers quiet rooms. The invoice archive holds seven years.",
        ),
        (
            "later.txt",
            "Mira moved her desk. Mira now prefers sunny rooms.",
        ),
        (
            "other.txt",
            "The build uses two runners and it is quick at that.",
        ),
    ]);
    let first = claim(
        "Mira prefers quiet rooms.",
        "quiet rooms",
        "ADD",
        None,
        None,
        None,
    );
    let mut archive = claim(
        "The invoice archive holds seven years.",
        "seven years",
        "ADD",
        None,
        None,
        None,
    );
    archive["subject"] = json!("invoice archive");
    archive["relation"] = json!("holds");
    for claim in [first, archive] {
        let draft = f.propose("file:notes.txt", claim);
        f.review(&draft, "approve", json!({})).unwrap();
    }
    let target = f.active("quiet rooms");
    let offered = |source: &str| -> Vec<Value> {
        f.prepare(json!({"source_id":source}))["context"]["targets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].clone())
            .collect()
    };
    assert_eq!(offered("file:later.txt"), [target["id"].clone()]);
    assert_eq!(offered("file:other.txt"), [] as [Value; 0]);
    assert_eq!(
        offered("file:notes.txt").len(),
        2,
        "its own claims, as before"
    );
    // The later session can now replace what the earlier one said.
    let mut next = claim(
        "Mira now prefers sunny rooms.",
        "sunny rooms",
        "SUPERSEDE",
        Some(s(&target, "id")),
        None,
        None,
    );
    next["evidence"][0]["id"] = json!("file:later.txt");
    let draft = f.propose("file:later.txt", next);
    f.review(&draft, "approve", json!({})).unwrap();
    f.active("sunny rooms");
    let old = f.memory(&target["memory_id"]);
    assert_eq!(old["state"], "retired", "{old}");
}

impl Fixture {
    fn note(&self, body: &str, dependencies: Value, extra: Value) -> Value {
        let mut args =
            self.args(json!({"title":"Deploys","body":body,"dependencies":dependencies}));
        for (key, value) in extra.as_object().unwrap() {
            args[key] = value.clone();
        }
        self.store.note(&self.workspace, &self.key, &args).unwrap()
    }
    fn confirm(&self, memory: &Value, missing: Value) -> graphicle_runtime::Result<Value> {
        let app = App::new(
            self.store.clone(),
            model::Config::default(),
            vec!["localhost".into()],
        )
        .unwrap();
        api::command(
            &app,
            &self.workspace,
            &self.key,
            "learning.confirm",
            &self.args(
                json!({"memory_id":memory["id"],"expected_revision":memory["revision"],
                "missing_sources":missing,"maintainer":"Ana","reason":"Still how we deploy"}),
            ),
        )
    }
    fn refresh_context(&self, memory: &Value, sources: Value) -> Value {
        self.store
            .refresh_context(
                &self.workspace,
                &self.key,
                &self.args(json!({"memory_id":memory["id"],"sources":sources})),
            )
            .unwrap()
    }
    fn propose_refresh(&self, args: Value) -> graphicle_runtime::Result<Value> {
        self.store.project_mutate(
            &self.workspace,
            &self.key,
            "learning.refresh.propose",
            &self.args(args),
        )
    }
}

const STEPS: &str = "## Deploys\n\nDeploys run on Tuesday.\n\nTwo people approve.";

#[test]
fn a_memory_whose_source_was_deleted_is_confirmed_by_naming_it() {
    let kept = ("team.txt", "Two people approve.");
    let f = Fixture::new(&[("deploys.txt", "Deploys run on Tuesday."), kept]);
    let note = f.note(STEPS, json!(["deploys.txt", "team.txt"]), json!({}));
    assert!(
        f.confirm(&note, json!([])).is_err(),
        "every source is there"
    );
    f.sync(&[kept]);
    let stale = f.memory(&note["id"]);
    assert_eq!(stale["stale"], true, "{stale}");
    // Only a confirmation that names what is missing, all of it, counts.
    for named in [
        json!([]),
        json!(["file:team.txt"]),
        json!(["file:deploys.txt", "file:team.txt"]),
        json!(["file:deploys.txt", 7]),
        json!("file:deploys.txt"),
    ] {
        let error = f.confirm(&stale, named).unwrap_err();
        assert!(
            error.message.contains("file:deploys.txt"),
            "{}",
            error.message
        );
    }
    f.confirm(&stale, json!(["file:deploys.txt"])).unwrap();
    let current = f.memory(&note["id"]);
    assert_eq!(current["stale"], false, "{current}");
    assert_eq!(current["state"], "reviewed");
    assert_eq!(current["revision"], 2);
    assert_eq!(current["body"], note["body"]);
    let record = &current["data"]["confirmed_without_source"][0];
    assert_eq!(record["id"], "file:deploys.txt");
    assert_eq!(record["maintainer"], "Ana");
    // It still rests on the source it has: a change there withholds it, and
    // confirming cannot get around that.
    f.sync(&[("team.txt", "Three people approve.")]);
    let changed = f.memory(&note["id"]);
    assert_eq!(changed["stale"], true);
    assert!(f.confirm(&changed, json!([])).is_err());
    assert!(f.confirm(&changed, json!(["file:team.txt"])).is_err());
}

#[test]
fn confirming_does_not_cover_a_source_that_changed() {
    let f = Fixture::new(&[
        ("deploys.txt", "Deploys run on Tuesday."),
        ("team.txt", "Two people approve."),
    ]);
    let note = f.note(STEPS, json!(["deploys.txt", "team.txt"]), json!({}));
    f.sync(&[("team.txt", "Three people approve.")]);
    let stale = f.memory(&note["id"]);
    let error = f.confirm(&stale, json!(["file:deploys.txt"])).unwrap_err();
    assert!(
        error.message.contains("also withheld for") && error.message.contains("file:team.txt"),
        "{}",
        error.message
    );
    assert_eq!(f.memory(&note["id"])["revision"], 1);
}

#[test]
fn a_refresh_reads_where_the_text_went_and_approval_confirms_what_is_missing() {
    let f = Fixture::new(&[("deploys.txt", "Deploys run on Tuesday.")]);
    let recall =
        json!({"name":"deploys","scopes":["project:larch"],"valid_from":"2026-01-01T00:00:00Z"});
    let note = f.note(STEPS, json!(["deploys.txt"]), json!({"recall":recall}));
    f.sync(&[("handbook.txt", "Deploys run on Thursday.")]);
    let blind = f.refresh_context(&note, Value::Null);
    assert_eq!(blind["missing_sources"][0]["id"], "file:deploys.txt");
    assert_eq!(blind["context"]["sources"], json!([]));
    let sources = json!(["file:handbook.txt"]);
    let prepared = f.refresh_context(&note, sources.clone());
    let context = &prepared["context"];
    let section = &context["document"]["sections"][0];
    let proposed = f
        .propose_refresh(json!({"memory_id":note["id"],"sources":sources,"context_sha256":context["sha256"],
            "operations":[{"op":"replace_block","section_id":section["id"],"block_id":section["blocks"][0]["id"],
                "text":"Deploys run on Thursday."}],
            "evidence":[{"id":"file:handbook.txt","quote":"Deploys run on Thursday."}]}))
        .unwrap();
    let draft = f.memory(&proposed["drafts"][0]["id"]);
    assert_eq!(
        draft["data"]["missing_sources"][0]["id"],
        "file:deploys.txt"
    );
    assert!(
        draft["data"]["warnings"]
            .to_string()
            .contains("file:deploys.txt")
    );
    // An approval that does not name the missing source changes nothing.
    let error = f.review(&draft, "approve", json!({})).unwrap_err();
    assert!(
        error.message.contains("confirm_missing_sources"),
        "{}",
        error.message
    );
    assert_eq!(f.memory(&note["id"])["revision"], 1);
    f.review(
        &draft,
        "approve",
        json!({"confirm_missing_sources":["file:deploys.txt"]}),
    )
    .unwrap();
    let current = f.memory(&note["id"]);
    assert_eq!(current["stale"], false, "{current}");
    assert!(s(&current, "body").contains("Deploys run on Thursday."));
    assert!(s(&current, "body").contains("Two people approve."));
    assert_eq!(
        current["data"]["confirmed_without_source"][0]["id"],
        "file:deploys.txt"
    );
    assert_eq!(current["data"]["recall"], note["data"]["recall"]);
}

#[test]
fn a_deleted_source_that_comes_back_needs_no_confirmation() {
    let (deploys, handbook) = (
        ("deploys.txt", "Deploys run on Tuesday."),
        ("handbook.txt", "Two people approve, one of them on call."),
    );
    let f = Fixture::new(&[deploys]);
    let note = f.note(STEPS, json!(["deploys.txt"]), json!({}));
    f.sync(&[handbook]);
    let sources = json!(["file:handbook.txt"]);
    let context = f.refresh_context(&note, sources.clone())["context"].clone();
    let section = &context["document"]["sections"][0];
    let proposed = f
        .propose_refresh(json!({"memory_id":note["id"],"sources":sources,"context_sha256":context["sha256"],
            "operations":[{"op":"replace_block","section_id":section["id"],"block_id":section["blocks"][1]["id"],
                "text":"Two people approve, one of them on call."}],
            "evidence":[{"id":"file:handbook.txt","quote":"Two people approve, one of them on call."}]}))
        .unwrap();
    f.sync(&[deploys, handbook]);
    let draft = f.memory(&proposed["drafts"][0]["id"]);
    f.review(&draft, "approve", json!({})).unwrap();
    let current = f.memory(&note["id"]);
    assert_eq!(current["stale"], false, "{current}");
    assert!(current["data"]["dependencies"]["deploys.txt"].is_string());
    assert!(current["data"].get("confirmed_without_source").is_none());
}

#[tokio::test]
async fn a_refresh_with_nothing_current_to_read_asks_no_model() {
    let f = Fixture::new(&[("deploys.txt", "Deploys run on Tuesday.")]);
    let note = f.note(STEPS, json!(["deploys.txt"]), json!({}));
    f.sync(&[("readme.txt", "Nothing about it.")]);
    let m = mock(Vec::new()).await;
    let job = f
        .run(&m, json!({"kind":"refresh","memory_id":note["id"]}))
        .await;
    assert_eq!(job["state"], "complete", "{job}");
    assert_eq!(
        job["result"]["missing_sources"][0]["id"],
        "file:deploys.txt"
    );
    assert!(m.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refresh_that_finds_nothing_to_change_can_make_the_memory_current() {
    let f = Fixture::new(&[("deploys.txt", "Deploys run on Tuesday.")]);
    let note = f.note(STEPS, json!(["deploys.txt"]), json!({}));
    f.sync(&[("deploys.txt", "Deploys run on Tuesday. Since May.")]);
    let evidence = json!([{"id":"file:deploys.txt","quote":"Deploys run on Tuesday."}]);
    let m = mock(vec![json!({"operations":[],"evidence":evidence})]).await;
    let job = f
        .run(&m, json!({"kind":"refresh","memory_id":note["id"]}))
        .await;
    let draft = &job["result"]["drafts"][0];
    assert_eq!(draft["body"], note["body"], "{job}");
    assert_eq!(
        f.memory(&note["id"])["stale"],
        true,
        "a draft approves nothing"
    );
    f.review(draft, "approve", json!({})).unwrap();
    let current = f.memory(&note["id"]);
    assert_eq!(current["stale"], false, "{current}");
    assert_eq!(current["body"], note["body"]);
}

#[tokio::test]
async fn a_refresh_that_changes_and_cites_nothing_gives_no_draft() {
    let f = Fixture::new(&[("deploys.txt", "Deploys run on Tuesday.")]);
    let note = f.note(STEPS, json!(["deploys.txt"]), json!({}));
    f.sync(&[("deploys.txt", "Deploys run on Tuesday. Since May.")]);
    let m = mock(vec![json!({"operations":[],"evidence":[]})]).await;
    let job = f
        .run(&m, json!({"kind":"refresh","memory_id":note["id"]}))
        .await;
    assert_eq!(job["result"], json!({"drafts":[],"changed":false}), "{job}");
    assert_eq!(f.memories().len(), 1);
}

#[tokio::test]
async fn a_session_that_leaves_no_room_to_ask_again_is_given_up() {
    let long = format!("{SESSION}user: {}\n", "word ".repeat(2_000));
    let f = Fixture::new(&[("session-1.txt", &long)]);
    let mut m = mock(vec![json!({"notes":[]}), noted()]).await;
    let input = json!({"source_id":"file:session-1.txt","title":"session-1.txt","recorded_at":null,
        "session_date":"2026-05-20","session":long});
    let tokens = model::request_tokens(
        graphicle_runtime::observer::INSTRUCTIONS,
        &input,
        &graphicle_runtime::observer::schema(40),
    );
    m.config.models.get_mut("fixture").unwrap().input_limit = tokens + 10;
    let args = json!({"kind":"observer_notes","include":["file:session-"],"max_calls":4});
    let round = f.run(&m, args.clone()).await;
    assert_eq!(round["result"]["complete"], true, "{round}");
    assert_eq!(round["result"]["units"]["without_notes"], 1, "{round}");
    let again = f.run(&m, args).await;
    assert_eq!(again["result"]["units"]["reused"], 1, "{again}");
    assert_eq!(m.asked.lock().unwrap().len(), 1);
}

/// Two sessions of different days, observed, and `observer.context` asked
/// about them.
async fn asked_by_date(args: Value) -> graphicle_runtime::Result<Value> {
    let day = |date: &str, line: &str| format!("Conversation date: {date}\n\nuser: {line}\n");
    let files = [
        (
            "session-a.txt",
            day("2026-05-02", "The meeting room was cold."),
        ),
        (
            "session-b.txt",
            day("2026-05-09", "Notes on the meeting notes."),
        ),
    ];
    let named: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let f = Fixture::new(&named);
    let line = |text: &str| json!({"notes":[{"text":text,"quotes":[text]}]});
    let m = mock(vec![
        line("The meeting room was cold."),
        line("Notes on the meeting notes."),
    ])
    .await;
    f.run(
        &m,
        json!({"kind":"observer_notes","include":["file:session-"]}),
    )
    .await;
    let app = App::new(f.store.clone(), m.config.clone(), vec!["localhost".into()]).unwrap();
    let mut asked = f.args(
        json!({"question":"Which meeting notes did I write on 2 May?",
        "question_time":"2026-05-20","ranked_tokens":500}),
    );
    for (key, value) in args.as_object().unwrap() {
        asked[key] = value.clone();
    }
    api::command(&app, &f.workspace, &f.key, "observer.context", &asked)
}

#[tokio::test]
async fn observer_context_reads_written_dates_only_when_asked_to() {
    for off in [json!({}), json!({"dates":false}), json!({"dates":null})] {
        let context = asked_by_date(off).await.unwrap();
        assert!(context.get("ranked_period").is_none(), "{context}");
        assert_eq!(context["ranked"][0]["source_id"], "file:session-b.txt");
    }
    let context = asked_by_date(json!({"dates":true})).await.unwrap();
    assert_eq!(
        context["ranked_period"],
        json!({"start":"2026-05-02","end":"2026-05-02"}),
        "{context}"
    );
    assert_eq!(
        context["ranked"][0]["source_id"], "file:session-a.txt",
        "{context}"
    );
    let error = asked_by_date(json!({"dates":"yes"})).await.unwrap_err();
    assert_eq!(error.message, "dates must be true or false");
}

#[tokio::test]
async fn sessions_dated_to_the_minute_or_with_a_spaced_offset_are_in_order() {
    let day = |date: &str, line: &str| format!("Conversation date: {date}\n\nuser: {line}\n");
    let files = [
        (
            "session-a.txt",
            day("2026-05-03 09:15", "Third entry here."),
        ),
        (
            "session-b.txt",
            day("2026-05-02 18:00 +02:00", "Second entry here."),
        ),
        (
            "session-c.txt",
            day("2026/05/02 10:30", "First entry here."),
        ),
    ];
    let named: Vec<(&str, &str)> = files.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let f = Fixture::new(&named);
    let line = |text: &str| json!({"notes":[{"text":text,"quotes":[text]}]});
    let m = mock(vec![
        line("First entry here."),
        line("Second entry here."),
        line("Third entry here."),
    ])
    .await;
    let round = f
        .run(
            &m,
            json!({"kind":"observer_notes","include":["file:session-"]}),
        )
        .await;
    assert_eq!(round["result"]["units"]["processed_now"], 3, "{round}");
}
