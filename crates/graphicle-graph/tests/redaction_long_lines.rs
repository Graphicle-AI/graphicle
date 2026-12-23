//! A long document on one line keeps its text through the redaction, however
//! many URLs it holds, and the URL credentials in it are still found.
use graphicle::security::redact_secrets;

fn records(n: usize, url: &str) -> String {
    let rows: Vec<String> = (0..n)
        .map(|i| format!(r#"{{"id":{i},"url":"{url}{i}","v":[{i},"a:b"]}}"#))
        .collect();
    format!("[{}]", rows.join(","))
}

#[test]
fn a_minified_document_with_many_urls_is_kept() {
    let doc = records(400, "https://h.example.com:8080/p/");
    assert!(doc.len() > 20_000);
    assert_eq!(redact_secrets(&doc), doc);
    let colons = format!("://{}", "a:".repeat(9_990));
    assert_eq!(redact_secrets(&colons), colons);
    let slashes = "://".repeat(6_600);
    assert_eq!(redact_secrets(&slashes), slashes);
}

#[test]
fn credentials_in_a_minified_document_are_found() {
    let doc = format!(
        "{} postgres://svc:hunter2@db/app {}",
        records(400, "https://h.example.com:8080/p/"),
        records(400, "https://h.example.com:8080/q/")
    );
    assert_eq!(
        redact_secrets(&doc),
        doc.replace("svc:hunter2", "[redacted]")
    );
}

/// Expected values: the answers of Graphify 0.9.132 `redact_secrets`.
#[test]
fn userinfo_reads_as_the_reference_pattern_does() {
    for (text, want) in [
        ("redis://:pw@cache", "redis://[redacted]@cache"),
        ("https://svc:p@ss@host/x", "https://[redacted]@host/x"),
        ("https://svc:ab/cd@host", "https://[redacted]@host"),
        ("https://user@host:80/a@b", "https://user@host:80/a@b"),
        ("https://a:b@/x", "https://a:b@/x"),
        ("https://a:b@?x@h", "https://a:b@?x@h"),
        ("https://a?b:c@h", "https://[redacted]@h"),
        ("https://a:b?c@h", "https://a:b?c@h"),
        ("https://a:b?c:d@h#e:f@g", "https://[redacted]@h#e:f@g"),
        ("a://b:c@d://e:f@g", "a://[redacted]@g"),
        (
            "a://b/c://d:e@f g://h:i@j",
            "a://b/c://[redacted]@f g://[redacted]@j",
        ),
        ("x://sk_live_abcdefghij12:pw@h", "x://[redacted]:pw@h"),
        ("x://u:AKIAABCDEFGHIJKLMNOP@h", "x://[redacted]@h"),
        ("://a:b\u{a0}@c", "://a:b\u{a0}@c"),
        ("é://ü:ö@ä", "é://[redacted]@ä"),
    ] {
        assert_eq!(redact_secrets(text), want, "{text}");
    }
}

#[test]
fn a_very_long_line_without_credentials_is_kept() {
    for unit in ["a", "word ", "\"k\":1,"] {
        let doc = unit.repeat(400_000 / unit.len());
        assert!(redact_secrets(&doc) == doc, "{unit}");
    }
    let key = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let doc = format!(
        "{} {key} {}",
        "word ".repeat(40_000),
        "word ".repeat(40_000)
    );
    assert!(redact_secrets(&doc) == doc.replace(key, "[redacted]"));
}
