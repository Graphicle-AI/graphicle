//! A JSON text from outside cannot use up the stack by hiding its nesting in
//! the marker key of `serde_json`'s raw values (RUSTSEC-2026-0650). The
//! parser would end the whole process, so reaching the end is the check.
use serde_json::Value;

fn nested(layers: usize) -> String {
    let mut nested = "1".to_string();
    for _ in 0..layers {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    nested
}

#[test]
fn nesting_hidden_in_a_raw_value_key_does_not_overflow_the_stack() {
    let parsed = serde_json::from_str::<Value>(&nested(400));
    // Read as an ordinary object or refused: either way it came back.
    if let Ok(value) = parsed {
        assert!(value.is_object());
    }
    assert!(serde_json::from_str::<Value>(&"[".repeat(100_000)).is_err());
}
