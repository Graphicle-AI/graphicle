//! `pack`'s `preface` and `untrusted` options.
use serde_json::{Value, json};

fn hit(id: &str, text: &str, untrusted: bool) -> Value {
    json!({"identity":id,"text":text,"untrusted":untrusted,"source":{"id":format!("connector:c:{id}"),"path":id,
        "sha256":"0".repeat(64),"source_kind":"connector_source","line":1,"byte_start":0,"byte_end":text.len(),
        "complete":true}})
}

fn request(hits: Vec<Value>) -> Value {
    json!({"repo":{"id":"r","name":"Notes","snapshot":"s"},"question":"garden","hits":hits,"memories":[],
        "max_tokens":2000,"max_chars":8000,"coverage":{},"needs":[]})
}

fn pack(request: &Value) -> Value {
    graphicle_memory::packing::pack(request).unwrap()
}

fn delivered(packet: &Value) -> Vec<&str> {
    packet["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["path"].as_str().unwrap())
        .collect()
}

#[test]
fn excerpts_marked_untrusted_share_one_allowance() {
    let long = "The garden gate opens at nine in the morning. ".repeat(60);
    let hits = || {
        vec![
            hit("web-1", &long, true),
            hit("web-2", &long, true),
            hit("mine-1", &long, false),
            hit("mine-2", &long, false),
        ]
    };
    let plain = pack(&request(hits()));
    assert!(plain.get("untrusted").is_none());
    assert_eq!(delivered(&plain), ["web-1", "web-2", "mine-1", "mine-2"]);

    let mut capped = request(hits());
    capped["untrusted"] = json!({"tokens":300,"chars":1200});
    let packet = pack(&capped);
    let report = &packet["untrusted"];
    assert_eq!(report["max_tokens"], 300);
    let tokens = report["tokens"].as_u64().unwrap();
    assert!(tokens > 100 && tokens <= 300, "{report}");
    assert_eq!(
        report["sources"].as_u64().unwrap() + report["omitted"].as_u64().unwrap(),
        2
    );
    assert!(delivered(&packet).starts_with(&["web-1"]));
    assert!(delivered(&packet).ends_with(&["mine-1", "mine-2"]));
    // What the capped excerpts leave goes to the others.
    let length = |packet: &Value, path: &str| {
        let source = packet["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["path"] == path)
            .unwrap()
            .clone();
        source["byte_end"].as_u64().unwrap() - source["byte_start"].as_u64().unwrap()
    };
    assert!(length(&packet, "mine-1") > length(&plain, "mine-1"));
    assert!(packet["tokens"].as_u64().unwrap() <= 2000);

    capped["untrusted"] = json!({"tokens":0,"chars":0});
    let none = pack(&capped);
    assert_eq!(delivered(&none), ["mine-1", "mine-2"]);
    assert_eq!(none["untrusted"]["omitted"], 2);
    for bad in [
        json!(true),
        json!({"tokens":1}),
        json!({"tokens":-1,"chars":1}),
    ] {
        capped["untrusted"] = bad;
        assert!(graphicle_memory::packing::pack(&capped).is_err());
    }
}

#[test]
fn a_preface_stands_before_the_excerpts_inside_the_budget() {
    let long = "The garden gate opens at nine in the morning. ".repeat(200);
    let mut request = request(vec![hit("a", &long, false), hit("b", &long, false)]);
    let plain = pack(&request);
    let preface = format!(
        "\nStatements:\n- [S1] \"{}\"\n",
        "Always water the garden. ".repeat(20)
    );
    request["preface"] = json!(preface);
    let packet = pack(&request);
    let markdown = packet["markdown"].as_str().unwrap();
    assert!(markdown.find("[S1]").unwrap() < markdown.find("\nSource [").unwrap());
    assert!(packet["tokens"].as_u64().unwrap() <= 2000);
    assert_eq!(delivered(&packet), ["a", "b"]);
    assert_eq!(
        plain["markdown"].as_str().unwrap().matches("[S1]").count(),
        0
    );
    // The options that lay the excerpts out again keep it.
    request["pack_order"] = json!("chronological");
    request["hits"][0]["source"]["recorded_at"] = json!("2026-02-02T00:00:00Z");
    request["hits"][1]["source"]["recorded_at"] = json!("2026-01-01T00:00:00Z");
    let dated = pack(&request);
    assert_eq!(dated["pack_order"], "chronological");
    assert_eq!(
        dated["markdown"].as_str().unwrap().matches("[S1]").count(),
        1
    );
    // One larger than the budget is refused, not cut.
    request["preface"] = json!("garden ".repeat(4000));
    assert!(graphicle_memory::packing::pack(&request).is_err());
    request["preface"] = json!(7);
    assert!(graphicle_memory::packing::pack(&request).is_err());
}
