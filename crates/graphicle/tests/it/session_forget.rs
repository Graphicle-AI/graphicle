//! `session.forget` reaches the copies of a session's turns that forks of it
//! hold: in stores of earlier releases, where a copy carries only the fork's
//! session id, and in stores that record what was inherited. It never
//! reaches the session a fork was made from, and says when it cannot tell.
use graphicle_runtime::{
    capture, deletion,
    store::{Store, s},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tempfile::TempDir;

const PARENT: &str = "0a0a0a0a-1111-4111-8111-000000000001";
const FORK: &str = "0b0b0b0b-2222-4222-8222-000000000002";
const SECOND: &str = "0c0c0c0c-3333-4333-8333-000000000003";
const OTHER: &str = "0d0d0d0d-4444-4444-8444-000000000004";
/// In every turn of the parent, and in nothing else.
const MARKER: &str = "Quillfeather";

struct Fixture {
    _dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
    repo: String,
    connector: String,
}

/// One stored turn: session, last part of its id, time, text, and the session
/// it is recorded as inherited from.
struct Turn<'a>(&'a str, &'a str, &'a str, String, Option<&'a str>);

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Forks").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"forks","name":"Forks"}),
            )
            .unwrap();
        let repo = s(&project, "id").to_string();
        let (connector, _) = store.agent_connector(&workspace, &key, &repo).unwrap();
        Self {
            _dir: dir,
            store,
            workspace,
            key,
            repo,
            connector,
        }
    }
    fn import(&self, client: &str, turns: &[Turn]) -> Value {
        let documents: Vec<Value> = turns
            .iter()
            .map(|Turn(session, last, time, text, parent)| {
                json!({"id":format!("{client}:{session}:{last}"),"title":format!("Turn {last}"),
                    "content":text,"source_timestamp":time,
                    "metadata":{"client":client,"session_id":session,"inherited_from":parent}})
            })
            .collect();
        self.store
            .import_documents(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"connector_id":self.connector,"documents":documents}),
            )
            .unwrap()
    }
    /// Say when a stored turn was first captured.
    fn captured_at(&self, id: &str, time: &str) {
        self.store
            .transaction(|db| {
                assert_eq!(
                    db.execute(
                        "UPDATE am_connector_versions SET created_at=? WHERE connector_id=? AND id=?",
                        graphicle_runtime::params![time, self.connector, id],
                    )?,
                    1,
                    "{id}"
                );
                Ok(())
            })
            .unwrap();
    }
    fn forget(&self, client: &str, session: &str, unproven: bool) -> Value {
        self.store
            .forget_session(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"client":client,"session_id":session,
                    "include_unproven":unproven}),
            )
            .unwrap()
    }
    /// `<session's first letter pair>:<last part>` of every stored turn, and
    /// whether any table still holds the marker.
    fn left(&self) -> (BTreeSet<String>, bool) {
        let db = self.store.connect().unwrap();
        let mut ids = BTreeSet::new();
        let mut marked = false;
        for table in [
            "am_connector_docs",
            "am_connector_versions",
            "am_connector_stage",
        ] {
            let mut statement = db
                .prepare(&format!("SELECT id,content FROM {table}"))
                .unwrap();
            for row in statement
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .unwrap()
            {
                let (id, content) = row.unwrap();
                let mut parts = id.split(':').skip(1);
                let session = parts.next().unwrap();
                ids.insert(format!("{}:{}", &session[..2], parts.next().unwrap()));
                marked |= content.contains(MARKER);
            }
        }
        (ids, marked)
    }
    fn verified(&self, reply: &Value) {
        for receipt in reply["receipts"].as_array().unwrap() {
            assert_eq!(receipt["verified_local"], true, "{receipt:#}");
            let checked = deletion::verify(
                &self.store,
                &self.workspace,
                &self.key,
                &json!({"receipt_id":receipt["id"]}),
            )
            .unwrap();
            assert_eq!(checked["complete"], true, "{checked:#}");
            for session in [PARENT, FORK, SECOND, OTHER, MARKER] {
                assert!(!receipt.to_string().contains(session), "{receipt:#}");
            }
        }
    }
}

fn ids(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|id| id.to_string()).collect()
}

fn text(prompt: &str) -> String {
    format!("user: {MARKER} {prompt}\nassistant: Done, {prompt}.")
}

fn own(prompt: &str) -> String {
    format!("user: {prompt}\nassistant: Done, {prompt}.")
}

const T: [&str; 5] = [
    "2026-12-01T10:00:00.120Z",
    "2026-12-01T10:07:00.340Z",
    "2026-12-01T10:15:00.560Z",
    "2026-12-02T09:00:00.780Z",
    "2026-12-02T09:30:00.900Z",
];

/// What 0.1.28 and earlier stored of a Claude Code session and its fork: the
/// fork's rows repeat the parent's first two turns under the fork's id.
fn released(f: &Fixture) {
    f.import(
        "claude-code",
        &[
            Turn(PARENT, "0001", T[0], text("plan the import"), None),
            Turn(PARENT, "0002", T[1], text("write it"), None),
            Turn(PARENT, "0003", T[2], text("ship it"), None),
        ],
    );
    f.import(
        "claude-code",
        &[
            Turn(FORK, "0001", T[0], text("plan the import"), None),
            // The fork left the turn before it was finished: another text.
            Turn(
                FORK,
                "0002",
                T[1],
                format!("user: {MARKER} write it\nassistant: Half."),
                None,
            ),
            Turn(FORK, "0003", T[3], own("try the other way"), None),
        ],
    );
    f.import(
        "claude-code",
        &[Turn(OTHER, "0001", T[4], own("unrelated work"), None)],
    );
}

#[test]
fn a_released_stores_fork_loses_its_copies_and_keeps_its_own_turns() {
    let f = Fixture::new();
    released(&f);
    // The parent was captured while it went on.
    f.captured_at(
        &format!("claude-code:{PARENT}:0001"),
        "2026-12-01T10:02:00Z",
    );
    let reply = f.forget("claude-code", PARENT, false);
    assert_eq!(f.left(), (ids(&["0b:0003", "0d:0001"]), false), "{reply:#}");
    assert_eq!(reply["forgotten_turns"], 3, "{reply:#}");
    assert_eq!(reply["forgotten_fork_turns"], 2);
    assert_eq!(reply["forks"], 1);
    assert!(reply.get("same_turns_kept").is_none(), "{reply:#}");
    let receipt = &reply["receipt"];
    assert_eq!(
        receipt["sources"]["document_hashes"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert_eq!(receipt["policy"]["fork_turns"], 2);
    f.verified(&reply);

    // The fork's transcript is read again, and a fork of the fork for the
    // first time: neither brings the forgotten turns back.
    let again = f.import(
        "claude-code",
        &[
            Turn(FORK, "0001", T[0], text("plan the import"), None),
            Turn(SECOND, "0002", T[1], text("write it"), None),
            Turn(
                SECOND,
                "r0123456789abcdef0123",
                T[2],
                text("ship it"),
                Some(FORK),
            ),
            Turn(SECOND, "0004", T[4], own("a third way"), None),
        ],
    );
    assert_eq!(again["forgotten_skipped"], 3, "{again:#}");
    assert_eq!(f.left(), (ids(&["0b:0003", "0c:0004", "0d:0001"]), false));
}

#[test]
fn forgetting_a_fork_leaves_the_session_it_was_forked_from() {
    let f = Fixture::new();
    released(&f);
    f.captured_at(
        &format!("claude-code:{PARENT}:0001"),
        "2026-12-01T10:02:00Z",
    );
    let reply = f.forget("claude-code", FORK, false);
    assert_eq!(
        f.left().0,
        ids(&["0a:0001", "0a:0002", "0a:0003", "0d:0001"]),
        "{reply:#}"
    );
    assert_eq!(reply["forgotten_fork_turns"], 0);
    assert_eq!(reply["same_turns_kept"][0]["session_id"], PARENT);
    assert_eq!(reply["same_turns_kept"][0]["turns"], 2);
    assert!(reply.get("notice").is_none(), "{reply:#}");
    f.verified(&reply);
    // What the parent wrote is not blocked for the parent.
    let again = f.import(
        "claude-code",
        &[Turn(PARENT, "0002", T[1], text("write it"), None)],
    );
    assert_eq!(again["imported"], 1, "{again:#}");
}

/// Both sessions were imported after both had ended: nothing shows which was
/// first, so the other one's turns stay until the caller says otherwise.
#[test]
fn an_order_that_cannot_be_proved_is_reported_and_nothing_else_is_erased() {
    let f = Fixture::new();
    released(&f);
    let reply = f.forget("claude-code", PARENT, false);
    assert_eq!(
        f.left().0,
        ids(&["0b:0001", "0b:0002", "0b:0003", "0d:0001"]),
        "{reply:#}"
    );
    assert_eq!(reply["same_turns_kept"][0]["session_id"], FORK);
    assert!(
        reply["notice"]
            .as_str()
            .unwrap()
            .contains("include_unproven")
    );
    assert_eq!(reply["receipt"]["policy"]["same_turns_kept"], 2);
    f.verified(&reply);

    let f = Fixture::new();
    released(&f);
    let reply = f.forget("claude-code", PARENT, true);
    assert_eq!(f.left(), (ids(&["0b:0003", "0d:0001"]), false), "{reply:#}");
    f.verified(&reply);
}

/// Codex stamps the copies in a fork with the fork's own time, so they are
/// told by their text, and the order by the times all being one moment.
#[test]
fn a_codex_fork_is_told_by_text_and_by_its_one_time() {
    let f = Fixture::new();
    let long = |prompt: &str| format!("{}{}", text(prompt), " All of it, in detail.".repeat(12));
    let short = "user: ok\nassistant: Good.".to_string();
    f.import(
        "codex",
        &[
            Turn(PARENT, "0001", T[0], long("plan"), None),
            Turn(PARENT, "0002", T[1], short.clone(), None),
            Turn(PARENT, "0003", T[2], long("build"), None),
        ],
    );
    f.import(
        "codex",
        &[
            Turn(FORK, "0001", T[3], long("plan"), None),
            Turn(FORK, "0002", T[3], short.clone(), None),
            Turn(FORK, "0003", T[3], long("build"), None),
            // The fork's own turn that happens to say the same.
            Turn(FORK, "0004", T[4], short.clone(), None),
        ],
    );
    let kept = f.forget("codex", OTHER, false);
    assert_eq!(kept["forgotten_turns"], 0);
    let reply = f.forget("codex", PARENT, false);
    assert_eq!(f.left(), (ids(&["0b:0004"]), false), "{reply:#}");
    assert_eq!(reply["forgotten_fork_turns"], 3);
    f.verified(&reply);
}

/// A store that records what was inherited: through a fork of a fork, and
/// also when the parent's own turns were never stored.
#[test]
fn recorded_copies_go_through_a_chain_of_forks() {
    let f = Fixture::new();
    let (one, two) = ("r00000000000000000001", "r00000000000000000002");
    f.import(
        "claude-code",
        &[
            Turn(PARENT, one, T[0], text("plan"), None),
            // The parent's second turn was stored only with its fork.
            Turn(FORK, two, T[1], text("build"), Some(PARENT)),
            Turn(FORK, "r0000000000000000000a", T[3], own("my way"), None),
            Turn(SECOND, two, T[1], text("build"), Some(FORK)),
            Turn(
                SECOND,
                "r0000000000000000000a",
                T[3],
                own("my way"),
                Some(FORK),
            ),
            Turn(
                SECOND,
                "r0000000000000000000b",
                T[4],
                own("their way"),
                None,
            ),
        ],
    );
    let reply = f.forget("claude-code", PARENT, false);
    assert_eq!(
        f.left(),
        (
            ids(&[
                "0b:r0000000000000000000a",
                "0c:r0000000000000000000a",
                "0c:r0000000000000000000b"
            ]),
            false
        ),
        "{reply:#}"
    );
    f.verified(&reply);
    let again = f.import(
        "claude-code",
        &[Turn(OTHER, two, T[1], text("build"), Some(SECOND))],
    );
    assert_eq!(again["forgotten_skipped"], 1, "{again:#}");

    // Forgetting the middle session takes its copies and its own turn from
    // the last one, and blocks nothing its parent wrote.
    let f = Fixture::new();
    f.import(
        "claude-code",
        &[
            Turn(PARENT, one, T[0], text("plan"), None),
            Turn(FORK, two, T[1], text("build"), Some(PARENT)),
            Turn(FORK, "r0000000000000000000a", T[3], own("my way"), None),
            Turn(
                SECOND,
                "r0000000000000000000a",
                T[3],
                own("my way"),
                Some(FORK),
            ),
        ],
    );
    let reply = f.forget("claude-code", FORK, false);
    assert_eq!(f.left().0, ids(&[&format!("0a:{one}")]), "{reply:#}");
    f.verified(&reply);
    let late = f.import(
        "claude-code",
        &[Turn(PARENT, two, T[1], text("build"), None)],
    );
    assert_eq!(late["imported"], 1, "{late:#}");

    // A fork that went on inside a copied turn, and a fork of that fork: the
    // text goes from both, and the first session may still store its turn.
    let f = Fixture::new();
    let mixed = format!("{} And the fork's own end.", text("plan"));
    f.import(
        "claude-code",
        &[
            Turn(FORK, one, T[0], mixed.clone(), Some(PARENT)),
            Turn(SECOND, one, T[0], mixed, Some(FORK)),
        ],
    );
    let reply = f.forget("claude-code", FORK, false);
    assert_eq!(f.left(), (ids(&[]), false), "{reply:#}");
    let late = f.import(
        "claude-code",
        &[Turn(PARENT, one, T[0], text("plan"), None)],
    );
    assert_eq!(late["imported"], 1, "{late:#}");
}

/// Two forks of one session, in a released store: forgetting one keeps the
/// other, and says that what they share is the first session's.
#[test]
fn a_sibling_fork_is_left_alone() {
    let f = Fixture::new();
    released(&f);
    f.captured_at(
        &format!("claude-code:{PARENT}:0001"),
        "2026-12-01T10:02:00Z",
    );
    f.import(
        "claude-code",
        &[
            Turn(SECOND, "0001", T[0], text("plan the import"), None),
            Turn(SECOND, "0002", T[1], text("write it"), None),
            Turn(SECOND, "0003", T[4], own("a third way"), None),
        ],
    );
    let reply = f.forget("claude-code", FORK, false);
    let left = ids(&[
        "0a:0001", "0a:0002", "0a:0003", "0c:0001", "0c:0002", "0c:0003", "0d:0001",
    ]);
    assert_eq!(f.left().0, left, "{reply:#}");
    let kept = reply["same_turns_kept"].as_array().unwrap();
    assert_eq!(kept.len(), 2, "{reply:#}");
    assert!(reply.get("notice").is_none(), "{reply:#}");
    // The first session's text goes from both forks.
    let reply = f.forget("claude-code", PARENT, false);
    assert_eq!(f.left(), (ids(&["0c:0003", "0d:0001"]), false), "{reply:#}");
    f.verified(&reply);
}

/// Two sessions that open with the same short words are not a session and its
/// fork, whatever their numbers and times say.
#[test]
fn the_same_short_turn_in_two_sessions_is_two_turns() {
    let f = Fixture::new();
    let hello = "user: hello\nassistant: Hello.".to_string();
    f.import(
        "codex",
        &[
            Turn(PARENT, "0001", T[0], hello.clone(), None),
            Turn(PARENT, "0002", T[1], text("plan"), None),
            Turn(OTHER, "0001", T[3], hello, None),
        ],
    );
    let reply = f.forget("codex", PARENT, true);
    assert_eq!(f.left().0, ids(&["0d:0001"]), "{reply:#}");
    assert!(reply.get("same_turns_kept").is_none(), "{reply:#}");
}

/// The blocks concern captured turns only: another connector's documents, and
/// ids that only look like a turn's, are stored as before.
#[test]
fn blocks_do_not_reach_other_documents() {
    let f = Fixture::new();
    f.import(
        "claude-code",
        &[Turn(PARENT, "0001", T[0], text("plan"), None)],
    );
    f.forget("claude-code", PARENT, false);
    let note = f.import("notes", &[Turn(OTHER, "0001", T[0], text("plan"), None)]);
    assert_eq!(note["imported"], 1, "{note:#}");
    let codex = f.import("codex", &[Turn(OTHER, "0001", T[0], own("other"), None)]);
    assert_eq!(codex["imported"], 1, "{codex:#}");
    assert_eq!(capture::CONNECTOR_NAME, "agent sessions");
}
