// Adapted from Graphify 0.9.131 (e003d6fa, #6087), Apache-2.0; see
// NOTICE.md.
// Upstream: tests/test_injection_sentinel_coverage.py
//! Document text is redacted of credential-shaped strings before it reaches
//! a backend's prompt; the hash in the wrapper still covers the original
//! bytes.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn wrap(rel: &str, content: &str) -> String {
    let v: Value = graphicle::dispatch(
        &json!({"operation": "llm", "function": "_wrap_untrusted", "rel": rel, "content": content}),
    )
    .unwrap();
    v.get("value")
        .and_then(Value::as_str)
        .or_else(|| v.as_str())
        .unwrap()
        .to_string()
}

#[test]
fn wrap_untrusted_redacts_secret_shaped_text_before_it_reaches_the_prompt() {
    let doc = "DATABASE_URL=postgres://admin:hunter2@db.internal/prod\ntoken ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let wrapped = wrap("ops/runbook.md", doc);
    assert!(!wrapped.contains("hunter2"), "{wrapped}");
    assert!(
        !wrapped.contains("ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
        "{wrapped}"
    );
    assert!(wrapped.contains("[redacted]"), "{wrapped}");
}

#[test]
fn wrap_untrusted_hash_still_covers_the_original_unredacted_bytes() {
    let doc = "token ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let wrapped = wrap("ops/runbook.md", doc);
    let hash = format!("{:x}", Sha256::digest(doc.as_bytes()));
    assert!(wrapped.contains(&hash), "{wrapped}");
}
