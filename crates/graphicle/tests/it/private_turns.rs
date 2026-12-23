//! Turns earlier releases stored of prompts that were private in full: the
//! prompt was dropped, what answered it was kept. Opening the store removes
//! them once, after a backup, with a receipt, and takes nothing else along.
use graphicle_runtime::{
    capture, deletion,
    store::{Store, s},
};
use serde_json::{Value, json};
use tempfile::TempDir;

const SESSION: &str = "0e0e0e0e-5555-4555-8555-000000000005";
/// In the answers to the private prompts only.
const MARKER: &str = "Quillfeather";

struct Fixture {
    dir: TempDir,
    store: Store,
    workspace: String,
    key: String,
    repo: String,
    connector: String,
}

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Private turns").unwrap();
        let (workspace, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let project = store
            .register(
                &workspace,
                &key,
                &json!({"project_key":"private","name":"Private"}),
            )
            .unwrap();
        let repo = s(&project, "id").to_string();
        let (connector, _) = store.agent_connector(&workspace, &key, &repo).unwrap();
        Self {
            dir,
            store,
            workspace,
            key,
            repo,
            connector,
        }
    }
    /// Store a turn as a released build did.
    fn turn(&self, number: usize, text: &str, dropped: usize) -> String {
        let id = format!("claude-code:{SESSION}:{number:04}");
        self.store
            .import_documents(
                &self.workspace,
                &self.key,
                &json!({"repository_id":self.repo,"connector_id":self.connector,"documents":[{
                    "id":id,"title":format!("Claude Code session 0e0e0e0e · turn {number} · "),"content":text,
                    "source_timestamp":format!("2026-12-01T10:0{number}:00Z"),
                    "metadata":{"client":"claude-code","session_id":SESSION,"turn":number,
                        "capture_policy":{"private_spans":"dropped","redaction_rules":capture::REDACTION_RULES,
                            "private_spans_dropped":dropped}}}]}),
            )
            .unwrap();
        format!("connector:{}:{id}", self.connector)
    }
    fn turns(&self) -> Vec<String> {
        let db = self.store.connect().unwrap();
        let mut statement = db
            .prepare("SELECT id FROM am_connector_docs ORDER BY id")
            .unwrap();
        statement
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|id| id.unwrap().rsplit(':').next().unwrap().to_string())
            .collect()
    }
    fn memories(&self) -> usize {
        self.store
            .project_read(
                &self.workspace,
                &self.key,
                "memories",
                &json!({"repository_id":self.repo}),
            )
            .unwrap()
            .as_array()
            .map_or(0, Vec::len)
    }
    fn receipts(&self) -> Vec<Value> {
        deletion::list(&self.store, &self.workspace, &self.key).unwrap()["receipts"]
            .as_array()
            .cloned()
            .unwrap()
    }
    fn open_again(&self) {
        drop(Store::open(self.dir.path()).unwrap());
    }
    fn propose(&self, source: &str, quote: &str, key: &str) {
        self.store
            .project_mutate(
                &self.workspace,
                &self.key,
                "memory.propose",
                &json!({"repository_id":self.repo,"kind":"note","title":format!("Note {key}"),"body":format!("About {key}."),
                    "evidence":[{"source_id":source,"quote":quote}],"idempotency_key":key}),
            )
            .unwrap();
    }
}

#[test]
fn stored_answers_to_private_prompts_go_once_when_the_store_opens() {
    let f = Fixture::new();
    let plain = f.turn(
        1,
        "user: Why does the deploy fail?\nassistant: The bucket is missing.",
        0,
    );
    let private = f.turn(
        2,
        &format!("user: \nassistant: Your salary at {MARKER} is on the third line."),
        1,
    );
    // A private span inside a prompt leaves the rest of it, and an empty
    // prompt whose policy records nothing dropped is not known to be private.
    f.turn(
        3,
        "user: Use the other account.\nassistant: Switched the account.",
        1,
    );
    f.turn(4, "user: \nassistant: A turn that dropped nothing.", 0);
    // Drafts written later: one cites the private turn, one does not.
    f.propose(&private, "is on the third line.", "private");
    f.propose(&plain, "The bucket is missing.", "plain");
    assert_eq!(f.memories(), 2);

    f.open_again();
    assert_eq!(f.turns(), ["0001", "0003", "0004"]);
    let db = f.store.connect().unwrap();
    for (table, column) in [
        ("am_connector_docs", "content"),
        ("am_connector_versions", "content"),
        ("repo_memory_revisions", "data"),
        ("am_claims", "data"),
    ] {
        let held: i64 = db
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE {column} LIKE ?"),
                [format!("%{MARKER}%")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(held, 0, "{table}");
    }
    assert_eq!(f.memories(), 1, "the draft about another turn stays");
    let receipts = f.receipts();
    assert_eq!(receipts.len(), 1, "{receipts:#?}");
    let checked = deletion::verify(
        &f.store,
        &f.workspace,
        &f.key,
        &json!({"receipt_id":receipts[0]["id"]}),
    )
    .unwrap();
    assert_eq!(checked["verified_local"], true, "{checked:#}");
    assert_eq!(checked["receipt"]["requested_by"], "upgrade");
    assert_eq!(
        checked["receipt"]["policy"]["rule"],
        "prompt_private_in_full"
    );
    // The backup that went first, once.
    let backups = || {
        std::fs::read_dir(f.dir.path().join("backups"))
            .unwrap()
            .count()
    };
    assert_eq!(backups(), 1);

    let versions = |f: &Fixture| -> i64 {
        f.store
            .connect()
            .unwrap()
            .query_row("SELECT count(*) FROM am_connector_versions", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let before = versions(&f);
    f.open_again();
    assert_eq!(
        (f.turns().len(), versions(&f), f.receipts().len(), backups()),
        (3, before, 1, 1)
    );
}

/// A person approved a memory that quotes the answer: the turn stays, marked,
/// and is not looked at again.
#[test]
fn a_private_turn_a_reviewed_memory_cites_is_kept() {
    let f = Fixture::new();
    let private = f.turn(2, "user: \nassistant: The nightly job runs at four.", 1);
    f.store
        .note(
            &f.workspace,
            &f.key,
            &json!({"repository_id":f.repo,"kind":"decision","title":"Nightly job","body":"The nightly job runs at four.",
                "evidence":[{"id":private,"quote":"The nightly job runs at four."}]}),
        )
        .unwrap();
    f.open_again();
    f.open_again();
    assert_eq!(f.turns(), ["0002"]);
    assert_eq!((f.memories(), f.receipts().len()), (1, 0));
    let metadata: String = f
        .store
        .connect()
        .unwrap()
        .query_row("SELECT metadata FROM am_connector_docs", [], |r| r.get(0))
        .unwrap();
    assert!(
        metadata.contains("\"private_prompt_kept\":true"),
        "{metadata}"
    );
}

/// A store without such turns gets no backup and no receipt.
#[test]
fn a_store_without_private_turns_is_opened_as_it_is() {
    let f = Fixture::new();
    f.turn(1, "user: Hello there\nassistant: Hello.", 0);
    f.open_again();
    assert!(!f.dir.path().join("backups").exists());
    assert!(f.receipts().is_empty());
}
