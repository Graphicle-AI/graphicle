//! `where`: a condition on the documents' metadata decides what a question
//! may read, before anything is ranked.
use graphicle_runtime::{
    model,
    store::{Store, s},
};
use serde_json::{Value, json};

struct Fixture {
    _dir: tempfile::TempDir,
    store: Store,
    w: String,
    key: String,
    r: String,
}
impl Fixture {
    /// Thirty sessions of a talkative user and one of another: the talkative
    /// one's repeat the question's words, so without a condition they fill
    /// every place.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let ws = store.create_workspace("Company").unwrap();
        let (w, key) = (s(&ws, "id").to_string(), s(&ws, "capability").to_string());
        let repository = store
            .register(&w, &key, &json!({"name":"Notes","project_key":"notes"}))
            .unwrap();
        let r = s(&repository, "id").to_string();
        let f = Self {
            _dir: dir,
            store,
            w,
            key,
            r,
        };
        let connector = f
            .store
            .connector_add(
                &f.w,
                &f.key,
                &f.args(json!({"kind":"jsonl","name":"sessions",
            "config":{"acl":{"workspace_readers":true,"credentials":[]}}})),
            )
            .unwrap();
        let mut documents: Vec<Value> = (0..30)
            .map(|i| json!({"id":format!("ben-{i}"),"title":"Chat","content":format!("user: Which garden gate opens at nine? The garden gate, the garden gate {i}."),
                "metadata":{"user_id":"ben","day":"2026-05-01","rank":i,"metadata":{"tags":["garden"]}}}))
            .collect();
        documents.push(json!({"id":"ana-1","title":"Chat","content":"user: We painted the fence near the gate.",
            "metadata":{"user_id":"ana","day":"2026-06-01","metadata":{"tags":["home","Paint"]}}}));
        documents
            .push(json!({"id":"loose","title":"Chat","content":"user: A gate without an owner."}));
        f.store
            .import_documents(
                &f.w,
                &f.key,
                &f.args(json!({"connector_id":connector["id"],"documents":documents})),
            )
            .unwrap();
        f
    }
    fn args(&self, mut args: Value) -> Value {
        args["repository_id"] = json!(self.r);
        args
    }
    fn ask(&self, options: Value) -> graphicle_runtime::Result<Value> {
        let mut args = self.args(json!({"question":"Which garden gate opens at nine?","limit":3}));
        for (key, value) in options.as_object().unwrap() {
            args[key] = value.clone();
        }
        self.store.project_context(&self.w, &self.key, &args)
    }
}

fn found(packet: &Value) -> Vec<String> {
    let mut ids: Vec<String> = packet["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| s(e, "id").rsplit(':').next().unwrap().to_string())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

#[test]
fn a_condition_filters_before_the_ranking() {
    let f = Fixture::new();
    let plain = f.ask(json!({})).unwrap();
    assert!(plain.get("filter").is_none());
    assert!(
        found(&plain).iter().all(|id| id.starts_with("ben-")),
        "{:?}",
        found(&plain)
    );
    let ana = json!({"path":["user_id"],"op":"eq","value":"ana"});
    for (expression, expected, searched) in [
        (ana.clone(), vec!["ana-1"], 1),
        (
            json!({"path":["metadata","tags"],"op":"icontains","value":"paint"}),
            vec!["ana-1"],
            1,
        ),
        (
            json!({"path":["day"],"op":"gte","value":"2026-05-02"}),
            vec!["ana-1"],
            1,
        ),
        (
            json!({"NOT":{"path":["user_id"],"op":"in","value":["ben","carl"]}}),
            vec!["ana-1", "loose"],
            2,
        ),
        (
            json!({"OR":[ana,{"path":["rank"],"op":"eq","value":7}]}),
            vec!["ana-1", "ben-7"],
            2,
        ),
    ] {
        let packet = f.ask(json!({"where":expression})).unwrap();
        assert_eq!(found(&packet), expected, "{expression}");
        assert_eq!(packet["filter"]["where"], expression);
        assert_eq!(packet["filter"]["documents_searched"], searched);
        assert_eq!(packet["filter"]["documents_excluded"], 32 - searched);
    }
}

#[test]
fn a_condition_joins_the_other_filters_and_a_wrong_one_is_refused() {
    let f = Fixture::new();
    let both = f
        .ask(json!({"metadata":{"user_id":"ben"},"where":{"path":["rank"],"op":"lt","value":2}}))
        .unwrap();
    assert_eq!(found(&both), ["ben-0", "ben-1"]);
    let none = f
        .ask(json!({"metadata":{"user_id":"ana"},"where":{"path":["rank"],"op":"exists"}}))
        .unwrap();
    assert!(found(&none).is_empty());
    let error = f.ask(json!({"where":{"user_id":"ana"}})).unwrap_err();
    assert!(error.message.starts_with("where: "), "{}", error.message);
    // An answer is refused when it is asked for, not when it runs.
    let error = f
        .store
        .enqueue(
            &f.w,
            &f.key,
            &f.args(json!({"kind":"basic","question":"q","where":{"AND":[]}})),
            &model::Config::default(),
        )
        .unwrap_err();
    assert!(error.message.starts_with("where: "), "{}", error.message);
}

#[test]
fn excluded_sources_are_neither_ranked_nor_composed() {
    let f = Fixture::new();
    let all = f.ask(json!({"metadata":{"user_id":"ben"}})).unwrap();
    let ids: Vec<Value> = all["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].clone())
        .collect();
    let left_out = &ids[..2];
    let packet = f
        .ask(json!({"metadata":{"user_id":"ben"},"exclude":left_out,"compose":true}))
        .unwrap();
    assert_eq!(packet["filter"]["documents_searched"], 28);
    let mut named = left_out.to_vec();
    named.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(packet["filter"]["exclude"], json!(named));
    assert!(!found(&packet).is_empty());
    for id in left_out {
        for part in ["evidence", "sources", "composition"] {
            assert!(!packet[part].to_string().contains(&id.to_string()), "{id}");
        }
    }
    for wrong in [
        json!([]),
        json!("ben-1"),
        json!([7]),
        json!(vec!["x"; 1001]),
    ] {
        let error = f.ask(json!({"exclude":wrong})).unwrap_err();
        assert!(error.message.contains("exclude"), "{}", error.message);
    }
    // A question to the workspace applies it in every project and says so.
    let packet = f
        .ask(json!({"scope":"workspace","metadata":{"user_id":"ben"},"exclude":left_out}))
        .unwrap();
    assert_eq!(packet["filter"], json!({"exclude":left_out}));
    for id in left_out {
        assert!(!packet["sources"].to_string().contains(&id.to_string()));
    }
    // Work that does not read the filter refuses it instead of ignoring it.
    let config = graphicle_runtime::model::Config::default();
    let error =
        graphicle_runtime::jobs::check(&json!({"kind":"extract","exclude":left_out}), &config)
            .unwrap_err();
    assert!(
        error.message.starts_with("exclude applies only"),
        "{}",
        error.message
    );
}
