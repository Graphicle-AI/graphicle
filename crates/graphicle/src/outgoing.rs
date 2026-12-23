//! What a model may be sent. Stored text can hold credentials: a `.env` file
//! that was synced, a token in a log someone imported, a password in a note.
//! No feature sends one to a model: every request of this program passes
//! [`body`] on its way out ([`crate::model`] builds no request without it),
//! and text for a model that runs inside the program passes [`texts`]
//! ([`crate::local_inference`]).
//!
//! The rules are those of captured turns ([`crate::capture::redaction`]), read
//! for a model that is asked about code, so they are best effort and no
//! guarantee. What is stored is not changed: a citation is still checked
//! against the original, so a quote that holds the marker is a wrong quote.
//!
//! A credential cut at the edge of an excerpt has lost the shape the rules
//! know it by. The callers that send excerpts know the sources they come from,
//! and pass the credentials of the whole sources ([`Secrets`]), whose pieces
//! are masked as well.
use crate::capture::redaction::{MARKER, Reader, redact_into};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::HashMap;

/// What a masked credential becomes in text for a model.
pub const REDACTED: &str = MARKER;

/// `text` without credentials.
pub fn text(text: &str) -> Cow<'_, str> {
    let mut masked = Vec::new();
    let out = redact_into(text, Reader::Model, &mut masked);
    if masked.is_empty() {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(out)
    }
}

/// [`text`] of each of `list`.
pub fn texts(list: &[String]) -> Vec<String> {
    list.iter().map(|item| text(item).into_owned()).collect()
}

/// Every string of `value` without credentials, the names of its fields too.
/// The value of a field named as a credential goes whole. A string that is
/// itself a JSON object or array is read as one, so that a credential in it
/// ends where its own string ends; what holds none keeps its bytes.
pub fn value(value: &Value) -> Value {
    let mut out = value.clone();
    clean(&mut out);
    out
}

/// Returns whether anything changed.
fn clean(value: &mut Value) -> bool {
    match value {
        Value::String(held) => {
            if held.starts_with(['{', '['])
                && let Ok(mut inner) = serde_json::from_str::<Value>(held)
                && (inner.is_object() || inner.is_array())
            {
                let changed = clean(&mut inner);
                if changed {
                    *held = inner.to_string();
                }
                return changed;
            }
            let cleaned = match text(held) {
                Cow::Owned(cleaned) => cleaned,
                Cow::Borrowed(_) => return false,
            };
            *held = cleaned;
            true
        }
        Value::Array(items) => items.iter_mut().fold(false, |any, item| clean(item) | any),
        Value::Object(fields) => {
            let mut changed = false;
            let names: Vec<String> = fields
                .keys()
                .filter(|name| matches!(text(name), Cow::Owned(_)))
                .cloned()
                .collect();
            if !names.is_empty() {
                changed = true;
                let held = std::mem::take(fields);
                *fields = held
                    .into_iter()
                    .map(|(name, held)| (text(&name).into_owned(), held))
                    .collect::<Map<_, _>>();
            }
            for (name, held) in fields.iter_mut() {
                if let Value::String(written) = held
                    && named(name, written)
                {
                    *written = REDACTED.into();
                    changed = true;
                } else {
                    changed |= clean(held);
                }
            }
            changed
        }
        _ => false,
    }
}

/// Whether the field `name` names a credential that `written` writes out: the
/// rule for `"name": "value"` in text.
fn named(name: &str, written: &str) -> bool {
    let word = name.to_ascii_lowercase();
    if !["key", "pass", "token", "secret", "credential", "dsn"]
        .iter()
        .any(|part| word.contains(part))
        || written == REDACTED
        || written.len() > 4096
    {
        return false;
    }
    let pair = format!("\"{name}\": {}", Value::String(written.into()));
    text(&pair) == format!("\"{name}\": \"{REDACTED}\"")
}

/// Fields of a request that hold what the provider made or needs back
/// unchanged, never text of ours.
const OPAQUE: [&str; 13] = [
    "model",
    "id",
    "call_id",
    "item_id",
    "file_id",
    "tool_call_id",
    "tool_use_id",
    "previous_response_id",
    "encrypted_content",
    "encrypted_index",
    "signature",
    "thoughtSignature",
    "prompt_cache_key",
];

/// The request `body` as it may leave: all its text without credentials, and
/// without the provider's own key `credential` should a text hold it. The
/// fields named in `own` (a profile's `extra_body`: configuration) stay as
/// they are, and so do ids and other opaque fields the provider gave
/// ([`OPAQUE`]) and images sent as data URLs.
pub fn body(body: &Value, own: impl Fn(&str) -> bool, credential: Option<&str>) -> Value {
    let mut out = body.clone();
    let credential = credential.filter(|key| key.len() >= 8);
    if let Some(fields) = out.as_object_mut() {
        for (name, held) in fields.iter_mut() {
            if !own(name) {
                request_field(name, held, credential);
            }
        }
    }
    out
}

fn request_field(name: &str, held: &mut Value, credential: Option<&str>) {
    match held {
        Value::String(written) => {
            if OPAQUE.contains(&name)
                || (matches!(name, "image_url" | "url" | "file_data")
                    && written.starts_with("data:image/"))
            {
                return;
            }
            clean(held);
            if let (Value::String(written), Some(key)) = (held, credential)
                && written.contains(key)
            {
                *written = written.replace(key, REDACTED);
            }
        }
        Value::Array(items) => {
            for item in items {
                // A message or a part: its fields have names of their own.
                let name = if item.is_object() { "" } else { name };
                request_field(name, item, credential);
            }
        }
        // What a tool was called with or answered: data, with names of its own.
        Value::Object(_) if ["input", "args", "arguments", "response"].contains(&name) => {
            clean(held);
        }
        Value::Object(fields) => {
            for (name, held) in fields.iter_mut() {
                request_field(name, held, credential);
            }
        }
        _ => {}
    }
}

/// Bytes at either end of a credential that name it: a piece of a credential
/// is recognised by its first or last bytes.
const EDGE: usize = 12;
/// Shortest credential whose pieces are looked for.
const WHOLE: usize = 16;

/// The credentials of whole sources, whose excerpts are about to be sent.
#[derive(Default)]
pub struct Secrets {
    pieces: Vec<String>,
}

impl Secrets {
    /// Add what the rules mask in the whole text of a source. Only values
    /// that look generated count: a piece of an ordinary word would be found
    /// in ordinary text.
    pub fn read(&mut self, source: &str) {
        let mut masked = Vec::new();
        redact_into(source, Reader::Model, &mut masked);
        for found in masked {
            // A key block: each of its lines is one.
            for piece in found.split(|c: char| c.is_whitespace() || matches!(c, '\\' | '"' | '\''))
            {
                let any = |class: fn(&u8) -> bool| piece.as_bytes().iter().any(class);
                if piece.len() >= WHOLE
                    && piece.is_ascii()
                    && any(u8::is_ascii_alphabetic)
                    && (any(u8::is_ascii_digit)
                        || (any(u8::is_ascii_uppercase) && any(u8::is_ascii_lowercase)))
                    && !piece.starts_with("-----")
                {
                    self.pieces.push(piece.to_string());
                }
            }
        }
        self.pieces.sort_unstable();
        self.pieces.dedup();
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// `text` without the credentials and without their pieces: from the
    /// first [`EDGE`] bytes of one as far as it goes, up to the last ones from
    /// as far back as it goes, and a text that is nothing but the middle of one.
    pub fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if self.is_empty() || text.len() < EDGE {
            return Cow::Borrowed(text);
        }
        let whole = text.trim();
        if whole.len() >= EDGE && self.pieces.iter().any(|piece| piece.contains(whole)) {
            return Cow::Owned(REDACTED.into());
        }
        let mut starts: HashMap<&[u8], Vec<&[u8]>> = HashMap::new();
        let mut ends: HashMap<&[u8], Vec<&[u8]>> = HashMap::new();
        for piece in &self.pieces {
            let piece = piece.as_bytes();
            starts.entry(&piece[..EDGE]).or_default().push(piece);
            ends.entry(&piece[piece.len() - EDGE..])
                .or_default()
                .push(piece);
        }
        let bytes = text.as_bytes();
        let mut found: Vec<(usize, usize)> = Vec::new();
        for at in 0..=bytes.len() - EDGE {
            let window = &bytes[at..at + EDGE];
            for piece in starts.get(window).into_iter().flatten() {
                let same = piece
                    .iter()
                    .zip(&bytes[at..])
                    .take_while(|(a, b)| a == b)
                    .count();
                found.push((at, at + same));
            }
            for piece in ends.get(window).into_iter().flatten() {
                let same = piece
                    .iter()
                    .rev()
                    .zip(bytes[..at + EDGE].iter().rev())
                    .take_while(|(a, b)| a == b)
                    .count();
                found.push((at + EDGE - same, at + EDGE));
            }
        }
        if found.is_empty() {
            return Cow::Borrowed(text);
        }
        found.sort_unstable();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (from, to) in found {
            match ranges.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => ranges.push((from, to)),
            }
        }
        // The pieces are ASCII, so every offset is a character's.
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (from, to) in ranges {
            out.push_str(&text[last..from]);
            out.push_str(REDACTED);
            last = to;
        }
        out.push_str(&text[last..]);
        Cow::Owned(out)
    }

    /// [`Secrets::mask`] on every string of `value`.
    pub fn mask_value(&self, value: &mut Value) {
        if self.is_empty() {
            return;
        }
        match value {
            Value::String(held) => {
                if let Cow::Owned(masked) = self.mask(held) {
                    *held = masked;
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.mask_value(item)),
            Value::Object(fields) => fields.values_mut().for_each(|held| self.mask_value(held)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn token() -> String {
        format!("ghp_{}", "aZ3kQ9wR".repeat(5))
    }

    #[test]
    fn json_text_is_cleaned_inside_its_strings_and_stays_json() {
        let token = token();
        let input = json!({
            "question":"What is the password?",
            "sources":[{"id":"file:.env","text":format!("DB_PASSWORD=letmein\nGH={token}\n")},
                {"id":"file:a.rs","text":"let token = next_token(input)?;"}],
            "settings":{"api_key":"Ab12Cd34Ef56","max_tokens":4096,"key":"value"},
        });
        // As the body of a request holds it: JSON text in a string.
        let sent = body(
            &json!({"model":"m","input":input.to_string()}),
            |_| false,
            None,
        );
        let read: Value = serde_json::from_str(sent["input"].as_str().unwrap()).unwrap();
        assert_eq!(
            read,
            json!({
                "question":"What is the password?",
                "sources":[{"id":"file:.env","text":format!("DB_PASSWORD={REDACTED}\nGH={REDACTED}\n")},
                    {"id":"file:a.rs","text":"let token = next_token(input)?;"}],
                "settings":{"api_key":REDACTED,"max_tokens":4096,"key":"value"},
            })
        );
        assert_eq!(value(&input), read);
        // A request without credentials leaves byte for byte.
        let clean = json!({"model":"m","input":"{\"b\": 1.50,  \"a\":[\"x\"]}"});
        assert_eq!(body(&clean, |_| false, None), clean);
    }

    #[test]
    fn what_the_provider_or_the_profile_put_in_a_request_stays() {
        let opaque = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVphYmNkZWZnaGlqa2xtbm9w".repeat(3);
        let image = format!("data:image/png;base64,{opaque}");
        let request = json!({
            "model":"m",
            "input":[
                {"type":"reasoning","id":"rs_1","encrypted_content":opaque},
                {"type":"message","role":"user","content":[
                    {"type":"input_text","text":"API_TOKEN=abcd1234"},
                    {"type":"input_image","image_url":image}]}],
            "messages":[{"content":[{"type":"image_url","image_url":{"url":image}}]}],
            "routing":{"api_key":"Ab12Cd34Ef56"},
        });
        let sent = body(&request, |name| name == "routing", Some("the-provider-key"));
        let mut expected = request.clone();
        expected["input"][1]["content"][0]["text"] = json!(format!("API_TOKEN={REDACTED}"));
        assert_eq!(sent, expected);
        // The key itself, should a text hold it.
        let sent = body(
            &json!({"input":"see the-provider-key here"}),
            |_| false,
            Some("the-provider-key"),
        );
        assert_eq!(sent["input"], format!("see {REDACTED} here"));
    }

    #[test]
    fn a_tools_arguments_are_data_with_names_of_their_own() {
        let sent = body(
            &json!({"messages":[{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"set",
                "input":{"password":"Battery9\n","id":token(),"path":"a.rs"}}]}]}),
            |_| false,
            None,
        );
        assert_eq!(
            sent["messages"][0]["content"][0],
            json!({"type":"tool_use","id":"toolu_1","name":"set",
                "input":{"password":REDACTED,"id":REDACTED,"path":"a.rs"}})
        );
    }

    /// A source cut into two excerpts at every place inside a credential: of
    /// neither side more than a few characters of it are left.
    #[test]
    fn a_credential_cut_by_an_excerpts_edge_is_masked_on_both_sides() {
        let key = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7VJTUt9Us8cKj";
        for (before, secret, after) in [
            ("run it with ", token(), " and wait"),
            (
                "url = redis://:",
                "s3cretPassw0rdOfTheCache".to_string(),
                "@cache:6379/0",
            ),
            (
                "SESSION_SECRET=",
                "q8Zr42LmXw7Tn5Vb".to_string(),
                "\nPORT=80",
            ),
            (
                "-----BEGIN PRIVATE KEY-----\n",
                format!("{key}\n{}", key.chars().rev().collect::<String>()),
                "\n-----END PRIVATE KEY-----\nend",
            ),
        ] {
            let source = format!("{before}{secret}{after}");
            let mut secrets = Secrets::default();
            secrets.read(&source);
            for cut in before.len()..=before.len() + secret.len() {
                for excerpt in [&source[..cut], &source[cut..]] {
                    let masked = secrets.mask(excerpt);
                    let sent = text(&masked);
                    for piece in secret.split('\n') {
                        for at in 0..=piece.len() - EDGE {
                            assert!(
                                !sent.contains(&piece[at..at + EDGE]),
                                "cut {cut}: {excerpt:?} -> {sent:?}"
                            );
                        }
                    }
                }
            }
            // The words around it stay.
            assert!(secrets.mask(&source[..before.len()]).ends_with(before));
        }
        // The middle of one, and a source without any.
        let mut secrets = Secrets::default();
        secrets.read(&token());
        assert_eq!(secrets.mask(&token()[8..30]), REDACTED);
        let mut none = Secrets::default();
        none.read("let token = next_token(input)?; // 12345678901234567890");
        assert!(none.is_empty());
    }

    #[test]
    fn a_large_request_is_cleaned_in_reasonable_time() {
        let line = "    let value = compute(index, &table[row], other.field) + 17; // step 12 of the plan\n";
        let mut source = line.repeat(4_000_000 / line.len());
        source.push_str(&token());
        let started = std::time::Instant::now();
        let sent = text(&source);
        println!("{} bytes in {:?}", source.len(), started.elapsed());
        assert!(sent.ends_with(REDACTED) && sent.len() < source.len());
    }
}
