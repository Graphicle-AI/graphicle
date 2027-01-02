//! `store_conversation` and `delete_conversation`: published only with
//! `--work-state`, one document per conversation, and no reach beyond it.
use graphicle_runtime::{
    api, model,
    store::{Store, s},
};
use serde_json::{Value, json};

struct Fixture {
    _dir: tempfile::TempDir,
    app: api::App,
    w: String,
    key: String,
    r: String,
}

impl Fixture {
    fn new() -> Self {
        crate::edition_setup();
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
        let mut app = api::App::new(store, model::Config::default(), vec![]).unwrap();
        app.mcp_work_state = true;
        Self {
            _dir: dir,
            app,
            w,
            key,
            r,
        }
    }
    fn rpc(&self, key: &str, method: &str, params: Value) -> Value {
        api::mcp(
            &self.app,
            &self.w,
            key,
            &self.r,
            &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .unwrap()
    }
    fn reply(&self, key: &str, name: &str, arguments: Value) -> Value {
        self.rpc(
            key,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )
    }
    fn call(&self, name: &str, arguments: Value) -> Value {
        let reply = self.reply(&self.key, name, arguments);
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        reply["result"]["structuredContent"].clone()
    }
    fn refused(&self, name: &str, arguments: Value) -> String {
        let reply = self.reply(&self.key, name, arguments);
        assert!(
            reply.get("error").is_some() || reply["result"]["isError"] == true,
            "{reply}"
        );
        reply.to_string()
    }
    fn text(&self, source: &Value) -> String {
        let read = self
            .app
            .worker
            .store
            .read_project_source(
                &self.w,
                &self.key,
                &json!({"repository_id":self.r,"source_id":source}),
            )
            .unwrap();
        s(&read, "quote").to_string()
    }
}

fn say(role: &str, content: &str) -> Value {
    json!({"role":role,"content":content})
}

#[test]
fn conversation_tools_are_published_only_with_the_switch_for_unreviewed_writes() {
    let names = |learning: bool, work_state: bool, tools: api::ToolSet| -> Vec<String> {
        let options = api::McpOptions {
            tools,
            ..Default::default()
        };
        api::mcp_tools_for(learning, work_state, &options)["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| s(tool, "name").to_string())
            .filter(|name| name.ends_with("_conversation"))
            .collect()
    };
    let both = ["store_conversation", "delete_conversation"];
    assert_eq!(names(false, true, api::ToolSet::All), both);
    assert_eq!(names(false, true, api::ToolSet::Memory), both);
    for (learning, work_state, tools) in [
        (false, false, api::ToolSet::All),
        (true, false, api::ToolSet::All),
        (true, true, api::ToolSet::Graph),
        (true, true, api::ToolSet::Essentials),
    ] {
        assert!(names(learning, work_state, tools).is_empty());
    }
    let mut f = Fixture::new();
    f.app.mcp_work_state = false;
    for name in both {
        assert!(f.refused(name, json!({})).contains("Tool unavailable"));
    }
}

#[test]
fn a_conversation_is_stored_once_grows_and_is_recalled() {
    let f = Fixture::new();
    let messages = json!([
        say("user", "My bike is teal."),
        {"role":"assistant","name":"Bo","content":"Noted."},
        say("assistant", " ")
    ]);
    let stored = f.call(
        "store_conversation",
        json!({"messages":messages,"date":"2026-05-01T18:30:00-07:00"}),
    );
    assert_eq!(stored["event"], "stored", "{stored}");
    assert_eq!(
        f.text(&stored["source_id"]),
        "Conversation date: 2026-05-01T18:30:00-07:00\n\nuser: My bike is teal.\n\nassistant (Bo): Noted.\n\n"
    );
    let again = f.call(
        "store_conversation",
        json!({"messages":messages,"date":"2026-05-01T18:30:00-07:00"}),
    );
    assert_eq!(
        (&again["event"], &again["source_id"]),
        (&json!("unchanged"), &stored["source_id"])
    );

    // By its id, and by the source id that recall cites it by.
    for (id, text) in [
        ("conversation_id", "It has a brass bell."),
        ("source_id", "And a basket."),
    ] {
        let added = f.call(
            "store_conversation",
            json!({"messages":[say("user", text)],"conversation_id":stored[id]}),
        );
        assert_eq!(
            (&added["event"], &added["conversation_id"]),
            (&json!("added"), &stored["conversation_id"])
        );
    }
    assert!(
        f.text(&stored["source_id"])
            .ends_with("Noted.\n\nuser: It has a brass bell.\n\nuser: And a basket.\n\n")
    );
    let recalled = f.call(
        "recall_project",
        json!({"question":"What bell does the bike have?"}),
    );
    let evidence = recalled["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 1, "{recalled}");
    assert_eq!(evidence[0]["id"], stored["source_id"]);
    assert_eq!(evidence[0]["recorded_at"], "2026-05-01T18:30:00-07:00");
    // The beginning again leaves what was added.
    f.call(
        "store_conversation",
        json!({"messages":messages,"date":"2026-05-01T18:30:00-07:00"}),
    );
    assert!(f.text(&stored["source_id"]).contains("basket"));
}

#[test]
fn private_text_and_credentials_are_not_stored() {
    let f = Fixture::new();
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let stored = f.call(
        "store_conversation",
        json!({"messages":[say("user", &format!("push with {token} <private>my notes</private>"))]}),
    );
    assert_eq!(stored["policy"]["credentials_redacted"], 1, "{stored}");
    assert_eq!(stored["policy"]["private_spans_dropped"], 1, "{stored}");
    let text = f.text(&stored["source_id"]);
    assert!(
        !text.contains("ghp_") && !text.contains("my notes"),
        "{text}"
    );
    f.refused(
        "store_conversation",
        json!({"messages":[say("user", "<private>all of it</private>")]}),
    );
}

#[test]
fn deleting_reaches_only_conversations_stored_here_and_is_remembered() {
    let f = Fixture::new();
    let store = &f.app.worker.store;
    let other = store
        .connector_add(
            &f.w,
            &f.key,
            &json!({"repository_id":f.r,"kind":"jsonl","name":"chats","config":{"acl":{"workspace_readers":true,"credentials":[]}}}),
        )
        .unwrap();
    store
        .import_documents(
            &f.w,
            &f.key,
            &json!({"repository_id":f.r,"connector_id":other["id"],"documents":[{"id":"s1","title":"t","content":"user: keep me\n"}]}),
        )
        .unwrap();
    let messages = json!([say("user", "The shed code is 4417.")]);
    let stored = f.call("store_conversation", json!({"messages":messages}));
    let kept = format!("connector:{}:s1", s(&other, "id"));
    // A source id must name the conversation's own source.
    let elsewhere = format!(
        "connector:{}:{}",
        s(&other, "id"),
        s(&stored, "conversation_id")
    );
    for id in ["s1", kept.as_str(), "unknown", elsewhere.as_str()] {
        let refused = f.refused("delete_conversation", json!({"conversation_id":id}));
        assert!(refused.contains("store_conversation"), "{refused}");
        f.refused(
            "store_conversation",
            json!({"messages":messages,"conversation_id":id}),
        );
    }
    assert_eq!(f.text(&json!(kept)), "user: keep me\n");

    // The whole sentence: a few digits can turn up in a checksum.
    let recall = || {
        let question = json!({"question":"What is the shed code?"});
        f.call("recall_project", question).to_string()
    };
    let told = "The shed code is 4417.";
    let recalled = recall();
    assert!(recalled.contains(told), "{recalled}");
    let deleted = f.call(
        "delete_conversation",
        json!({"conversation_id":stored["source_id"]}),
    );
    assert_eq!(deleted["receipts"][0]["verified_local"], true, "{deleted}");
    let recalled = recall();
    assert!(!recalled.contains(told), "{recalled}");
    let again = f.call("store_conversation", json!({"messages":messages}));
    assert_eq!(again["event"], "forgotten", "{again}");
    assert!(again["conversation_id"].is_null());
}

#[test]
fn a_reader_and_an_agent_key_cannot_store_or_delete() {
    let f = Fixture::new();
    let stored = f.call(
        "store_conversation",
        json!({"messages":[say("user", "Keep this.")]}),
    );
    for role in ["reader", "agent"] {
        let grant = f
            .app
            .worker
            .store
            .grant(&f.w, &f.key, &json!({"label":role,"role":role}))
            .unwrap();
        let key = s(&grant, "capability");
        for (name, arguments) in [
            (
                "store_conversation",
                json!({"messages":[say("user", "Mine.")]}),
            ),
            (
                "store_conversation",
                json!({"messages":[say("user", "Mine.")],"conversation_id":stored["conversation_id"]}),
            ),
            (
                "delete_conversation",
                json!({"conversation_id":stored["conversation_id"]}),
            ),
        ] {
            let reply = f.reply(key, name, arguments);
            assert_eq!(reply["result"]["isError"], true, "{role} {name}: {reply}");
        }
    }
    assert_eq!(f.text(&stored["source_id"]), "user: Keep this.\n\n");
}
