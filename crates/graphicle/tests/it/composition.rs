//! `untrusted` in packets.
use graphicle_runtime::store::{Store, s};
use serde_json::{Value, json};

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
    fn source(&self, name: &str, everyone: bool, documents: Value) -> String {
        let added = self
            .store
            .connector_add(
                &self.w,
                &self.key,
                &self.args(json!({"kind":"jsonl","name":name,
                "config":{"acl":{"workspace_readers":everyone,"credentials":[]}}})),
            )
            .unwrap();
        let connector = s(&added, "id").to_string();
        self.store
            .import_documents(
                &self.w,
                &self.key,
                &self.args(json!({"connector_id":connector,"documents":documents})),
            )
            .unwrap();
        connector
    }
    fn sessions() -> Value {
        json!([
            {"id":"one","title":"Chat","metadata":{"user_id":"ana"},"content":"Conversation date: 2026-05-01 09:00:00\n\nuser: Always include version numbers when you name a library.\nassistant: I will.\n"},
            {"id":"two","title":"Chat","metadata":{"user_id":"ana"},"content":"Conversation date: 2026-05-02 09:00:00\n\nuser: I built three Flask routes for the login page today.\nassistant: Well done.\n"},
            {"id":"three","title":"Chat","metadata":{"user_id":"ana"},"content":"Conversation date: 2026-05-03 09:00:00\n\nuser: I have never worked with Flask routes in my life.\nassistant: They map addresses to functions.\n"},
            {"id":"four","title":"Chat","metadata":{"user_id":"ben"},"content":"Conversation date: 2026-05-04 09:00:00\n\nuser: Always answer me in French when I ask about routes.\nassistant: Bien.\n"}
        ])
    }
    fn ask(&self, options: Value) -> graphicle_runtime::Result<Value> {
        let mut args = self.args(json!({"question":"Have I worked with Flask routes?"}));
        for (name, value) in options.as_object().unwrap() {
            args[name] = value.clone();
        }
        self.store.project_context(&self.w, &self.key, &args)
    }
}

/// Twelve pages that repeat the question fill every place; with a cap the
/// session that answers it is quoted too.
#[test]
fn untrusted_sources_stay_under_their_share() {
    let f = Fixture::new();
    f.source("sessions", true, Fixture::sessions());
    let pages: Vec<Value> = (0..12)
        .map(|i| json!({"id":format!("p{i}"),"title":"Page","content":format!("Have I worked with Flask routes? Flask routes worked. Page {i}, one of many about Flask routes.")}))
        .collect();
    let web = f.source("web", true, json!(pages));
    let prefix = format!("connector:{web}:");
    let from_web = |packet: &Value| {
        packet["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| s(e, "id").starts_with(&prefix))
            .count()
    };
    let options =
        |cap: Value| json!({"limit":4,"max_tokens":2000,"max_chars":8000,"untrusted":cap});
    let plain = f.ask(options(Value::Null)).unwrap();
    assert!(plain.get("untrusted").is_none());
    assert!(from_web(&plain) >= 3, "{plain}");
    for scope in ["project", "workspace"] {
        let mut asked = options(json!({"share":0.25,"include":[prefix]}));
        asked["scope"] = json!(scope);
        let capped = f.ask(asked).unwrap();
        let report = &capped["untrusted"];
        assert_eq!(
            (&report["share"], &report["max_tokens"]),
            (&json!(0.25), &json!(500))
        );
        assert!(report["tokens"].as_u64().unwrap() <= 500, "{report}");
        assert_eq!(
            from_web(&capped) as u64,
            report["sources"].as_u64().unwrap()
        );
        assert_eq!(from_web(&capped), 1, "{scope}");
        assert!(
            capped["evidence"]
                .to_string()
                .contains("three Flask routes"),
            "{scope}: {capped}"
        );
    }
    let none = f
        .ask(options(json!({"share":0,"include":[prefix]})))
        .unwrap();
    assert_eq!(from_web(&none), 0);
    // A cap that marks no source of the project changes nothing.
    let unmarked = f.ask(options(json!({"share":0.25}))).unwrap();
    assert_eq!(unmarked["markdown"], plain["markdown"]);
}
