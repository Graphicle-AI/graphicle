// Adapted from Graphify 0.9.137 (1ecd1cd3), Apache-2.0; see NOTICE.md.
// Upstream: graphify/llm.py
//! Structured response recovery and partial-result bookkeeping (llm.py).
use crate::{
    Result,
    build::Diagnostics,
    exporters::common::truth,
    file_slice::{Unit, unit_path},
    python_compat::{repr_string, string},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::LazyLock};
pub const KEYS: [&str; 3] = ["nodes", "edges", "hyperedges"];
pub const MAX_JSON: usize = 10 * 1024 * 1024;
pub fn empty() -> Value {
    json!({"nodes":[],"edges":[],"hyperedges":[]})
}
pub fn sanitize(mut v: Value, d: &mut Diagnostics) -> Value {
    let Some(m) = v.as_object_mut() else {
        return empty();
    };
    for key in KEYS {
        if let Some(a) = m.get_mut(key).filter(|v| !v.is_null()) {
            if let Some(a) = a.as_array_mut() {
                a.retain(Value::is_object)
            } else {
                *a = json!([])
            }
        }
    }
    if let Some(hs) = m.get_mut("hyperedges").and_then(Value::as_array_mut) {
        for he in hs {
            if he["nodes"].is_array() {
                // The llm.py choke point only coerces the nodes list. Preserve any
                // alternate keys here; full build normalization owns their removal.
                let mut temporary = json!({"id":he.get("id").cloned().unwrap_or(json!("?")),"nodes":he["nodes"].clone()});
                d.stderr
                    .extend(crate::hyperedge_members::normalize(&mut temporary));
                he["nodes"] = temporary["nodes"].take();
            }
        }
    }
    v
}
pub fn balanced_object(text: &str, start: usize) -> Option<String> {
    let chars: Vec<_> = text.chars().collect();
    let mut depth = 0_i64;
    let mut quoted = false;
    let mut escape = false;
    for i in start..chars.len() {
        let c = chars[i];
        if escape {
            escape = false;
            continue;
        }
        if c == '\\' {
            escape = true;
            continue;
        }
        if c == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        if c == '{' {
            depth += 1
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                return Some(chars[start..=i].iter().collect());
            }
        }
    }
    None
}
pub fn object_candidates(text: &str) -> Vec<usize> {
    let chars: Vec<_> = text.chars().collect();
    let mut preferred = vec![];
    let mut rest = vec![];
    for (i, c) in chars.iter().enumerate() {
        if *c != '{' {
            continue;
        }
        let window: String = chars[i..(i + 200).min(chars.len())].iter().collect();
        let bucket = if KEYS.iter().any(|k| window.contains(&format!("\"{k}\""))) {
            &mut preferred
        } else {
            &mut rest
        };
        if bucket.len() < 64 {
            bucket.push(i)
        } else if preferred.len() >= 64 && rest.len() >= 64 {
            break;
        }
    }
    preferred.extend(rest);
    preferred
}
pub fn fragment_candidates(text: &str) -> Vec<String> {
    fragment_candidate_spans(text)
        .into_iter()
        .map(|(c, _, _)| c)
        .collect()
}
/// [`fragment_candidates`] with each candidate's source span, in characters
/// (Graphify 0.9.109, #5192).
pub fn fragment_candidate_spans(text: &str) -> Vec<(String, usize, usize)> {
    static FENCES: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?s)```[ \t]*([A-Za-z0-9_+-]*)[ \t]*\r?\n(.*?)```").unwrap()
    });
    let char_at = |byte: usize| text[..byte].chars().count();
    let mut fences: Vec<_> = FENCES
        .captures_iter(text)
        .map(|c| {
            let body = c.get(2).unwrap();
            (
                !["json", ""].contains(&c[1].to_lowercase().as_str()),
                crate::llm_config::trim(&c[2]).to_owned(),
                char_at(body.start()),
                char_at(body.end()),
            )
        })
        .collect();
    fences.sort_by_key(|c| c.0);
    let mut out: Vec<_> = fences.into_iter().map(|c| (c.1, c.2, c.3)).collect();
    out.extend(object_candidates(text).into_iter().filter_map(|i| {
        balanced_object(text, i).map(|blob| {
            let n = blob.chars().count();
            (blob, i, i + n)
        })
    }));
    out
}
/// The graph fragments of a JSON array: its objects with any extraction
/// content.
fn array_fragments(items: &[Value]) -> Vec<&Value> {
    let mut scratch = Diagnostics::default();
    items
        .iter()
        .filter(|item| {
            item.is_object() && {
                let cand = sanitize((*item).clone(), &mut scratch);
                KEYS.iter().any(|k| truth(&cand[*k]))
            }
        })
        .collect()
}
/// A key-sorted copy, for comparing two fragments.
fn sorted_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys = m.keys().collect::<Vec<_>>();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), sorted_keys(&m[k])))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}
pub fn parse(raw: &str, d: &mut Diagnostics) -> Value {
    if raw.chars().count() > MAX_JSON {
        d.stderr.push(format!("[graphicle] LLM response exceeds {MAX_JSON} bytes ({} bytes); refusing to parse and dropping chunk.",raw.chars().count()));
        return empty();
    }
    static THINK: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
        fancy_regex::Regex::new(r"(?is)<(think|thinking|reasoning)>.*?</\1>").unwrap()
    });
    // The expression looks back at the tag's name, so it is given up after a
    // number of steps that a long answer full of open tags reaches; the
    // answer is then read as it is.
    let stripped = THINK
        .try_replacen(raw, 0, " ")
        .unwrap_or_else(|_| raw.into());
    let stripped = crate::llm_config::trim(&stripped);
    if let Ok(p) = serde_json::from_str::<Value>(stripped) {
        if p.is_object() {
            return sanitize(p, d);
        }
        // A single-element array wrapping one fragment is unambiguous; zero
        // or several are refused rather than keeping only the first
        // (Graphify 0.9.109, #5192).
        if let Some(items) = p.as_array() {
            let frags = array_fragments(items);
            if let [one] = frags.as_slice() {
                return sanitize((*one).clone(), d);
            }
            d.stderr.push("[graphicle] LLM returned an array instead of one graph fragment; refusing to accept only its first object.".into());
            return empty();
        }
    }
    let mut empty_fragment = None;
    let mut fallback = None;
    // Independent fragments with content are ambiguous: keeping only the
    // first would cache missing content as complete (Graphify 0.9.109,
    // #5192).
    let mut content: Vec<(Value, usize, usize)> = vec![];
    for (candidate, start, end) in fragment_candidate_spans(stripped) {
        if content
            .iter()
            .any(|(_, left, right)| *left <= start && end <= *right)
        {
            continue;
        }
        let Ok(mut p) = serde_json::from_str::<Value>(&candidate) else {
            continue;
        };
        let unwrapped = match p.as_array().map(Vec::as_slice).map(array_fragments) {
            Some(frags) if frags.len() > 1 => {
                d.stderr.push("[graphicle] LLM returned an array of graph fragments; refusing to accept only its first object.".into());
                return empty();
            }
            Some(frags) => frags.first().map(|one| (*one).clone()),
            None => None,
        };
        if let Some(one) = unwrapped {
            p = one;
        }
        let Some(m) = p.as_object() else { continue };
        if KEYS.iter().any(|k| m.contains_key(*k)) {
            let p = sanitize(p, d);
            if KEYS.iter().any(|k| truth(&p[*k])) {
                content.push((p, start, end));
                continue;
            }
            if empty_fragment.is_none() {
                empty_fragment = Some(p)
            }
        } else if fallback.is_none() {
            fallback = Some(p)
        }
    }
    let mut distinct: Vec<(String, Value)> = vec![];
    for (cand, start, end) in &content {
        if content.iter().any(|(_, left, right)| {
            *left <= *start && *end <= *right && (*left, *right) != (*start, *end)
        }) {
            continue;
        }
        let signature = sorted_keys(&json!({
            "nodes": cand.get("nodes").cloned().unwrap_or(json!([])),
            "edges": cand.get("edges").cloned().unwrap_or(json!([])),
            "hyperedges": cand.get("hyperedges").cloned().unwrap_or(json!([])),
        }))
        .to_string();
        if !distinct.iter().any(|(s, _)| *s == signature) {
            distinct.push((signature, cand.clone()));
        }
    }
    if distinct.len() > 1 {
        d.stderr.push("[graphicle] LLM returned multiple independent graph fragments; refusing to cache only the first as a complete extraction.".into());
        return empty();
    }
    if let Some((_, p)) = distinct.into_iter().next() {
        return p;
    }
    if let Some(p) = empty_fragment.or(fallback) {
        return sanitize(p, d);
    }
    d.stderr.push(format!(
        "[graphicle] LLM returned invalid JSON, skipping chunk (first 200 chars: {})",
        repr_string(&raw.chars().take(200).collect::<String>())
    ));
    empty()
}
pub fn anthropic_text<'a>(content: &'a Value, default: Option<&'a str>) -> Option<&'a str> {
    content
        .as_array()
        .and_then(|a| {
            a.iter().find_map(|b| {
                if b.get("type")
                    .is_some_and(|v| !v.is_null() && v.as_str() != Some("text"))
                {
                    return None;
                }
                b["text"]
                    .as_str()
                    .filter(|s| !crate::llm_config::trim(s).is_empty())
            })
        })
        .or(default)
}
pub fn bedrock_text<'a>(resp: &'a Value, default: &'a str) -> &'a str {
    resp["output"]["message"]["content"]
        .as_array()
        .and_then(|a| {
            a.iter().find_map(|b| {
                b["text"]
                    .as_str()
                    .filter(|s| !crate::llm_config::trim(s).is_empty())
            })
        })
        .unwrap_or(default)
}
pub fn hollow(raw: Option<&str>, v: &Value) -> bool {
    raw.is_none_or(|s| crate::llm_config::trim(s).is_empty()) || !KEYS.iter().any(|k| truth(&v[*k]))
}
pub fn mark_hollow(v: &mut Value, raw: Option<&str>, backend: &str, d: &mut Diagnostics) {
    if v["finish_reason"].as_str() != Some("length") && hollow(raw, v) {
        d.stderr.push(format!("[graphicle] {} returned a hollow response (content={}, output_tokens={}); will retry the same chunk (a hollow response is not a size problem, so the chunk is not bisected).",if backend.is_empty(){"backend"}else{backend},if raw.is_none_or(|s|crate::llm_config::trim(s).is_empty()){"empty"}else{"no nodes/edges"},string(v.get("output_tokens").unwrap_or(&json!(0)))));
        v["finish_reason"] = json!("hollow");
    }
}
pub fn envelope_after_preamble(stdout: &str) -> Option<Value> {
    let mut attempts = 0usize;
    let mut line_start = true;
    for (i, c) in stdout.char_indices() {
        if line_start && matches!(c, '{' | '[') {
            attempts += 1;
            if attempts > 64 {
                break;
            }
            let mut stream = serde_json::Deserializer::from_str(&stdout[i..]).into_iter::<Value>();
            if let Some(Ok(v)) = stream.next()
                && (v.is_object() || v.is_array())
            {
                return Some(v);
            }
        }
        line_start = c == '\n' || (line_start && c.is_ascii_whitespace());
    }
    None
}
pub fn cli_envelope(stdout: &str) -> Result<Value> {
    let value = serde_json::from_str(stdout)
        .or_else(|e| envelope_after_preamble(stdout).ok_or(e))
        .map_err(|e| {
            format!(
                "claude -p produced unparseable JSON envelope: {e}; first 500 chars of stdout: {}",
                repr_string(&stdout.chars().take(500).collect::<String>())
            )
        })?;
    if let Value::Array(a) = value {
        Ok(a.iter().rev().find(|v|v["type"].as_str()==Some("result")).or_else(||a.last().filter(|v|v.is_object())).cloned().ok_or_else(||format!("claude -p returned a JSON array with no result object; first 500 chars of stdout: {}",repr_string(&stdout.chars().take(500).collect::<String>())))?)
    } else if value.is_object() {
        Ok(value)
    } else {
        Err("claude -p returned a non-object envelope".into())
    }
}
pub fn cli_error_from(e: &Value) -> String {
    if !truth(&e["is_error"]) {
        return String::new();
    }
    e["result"]
        .as_str()
        .map(crate::llm_config::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unspecified error")
        .to_owned()
}
pub fn cli_error(stdout: &str) -> String {
    let Ok(e) = cli_envelope(stdout) else {
        return String::new();
    };
    cli_error_from(&e)
}
pub fn mark_partial(result: &mut Value) {
    for key in KEYS {
        if let Some(a) = result[key].as_array_mut() {
            for v in a {
                if v.is_object() {
                    v["_partial"] = json!(true)
                }
            }
        }
    }
}
pub fn chunk_partial_files(chunk: &[Unit]) -> Vec<String> {
    chunk
        .iter()
        .map(|u| unit_path(u).to_string_lossy().into_owned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
pub fn merged_partial_files(results: &[&Value]) -> Vec<String> {
    results
        .iter()
        .flat_map(|v| v["_partial_files"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
pub fn partial_source_files(v: &Value) -> Vec<String> {
    let mut out: BTreeSet<_> = merged_partial_files(&[v]).into_iter().collect();
    for key in KEYS {
        if let Some(a) = v[key].as_array() {
            for n in a {
                if truth(&n["_partial"]) && truth(&n["source_file"]) {
                    out.insert(string(&n["source_file"]));
                }
            }
        }
    }
    out.into_iter().collect()
}
pub fn strip_partial_markers(v: &mut Value) {
    for key in KEYS {
        if let Some(a) = v[key].as_array_mut() {
            for n in a {
                if let Some(m) = n.as_object_mut() {
                    m.shift_remove("_partial");
                }
            }
        }
    }
}
pub fn merge_into(merged: &mut Value, result: &Value) {
    for key in KEYS {
        if let Some(a) = result[key].as_array() {
            if merged[key].is_null() {
                merged[key] = json!([])
            }
            merged[key]
                .as_array_mut()
                .unwrap()
                .extend(a.iter().cloned())
        }
    }
    for key in ["input_tokens", "output_tokens"] {
        merged[key] = json!(merged[key].as_i64().unwrap_or(0) + result[key].as_i64().unwrap_or(0))
    }
    if truth(&result["_partial_files"]) {
        merged["_partial_files"] = json!(merged_partial_files(&[merged, result]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer that opens thousands of reasoning tags and closes none
    /// takes the expression that removes them past its number of steps: the
    /// answer is read as it is, and what it holds beside the tags is kept.
    #[test]
    fn an_answer_full_of_open_reasoning_tags_is_read_as_it_is() {
        let tags = "<think>".repeat(3000);
        let mut said = Diagnostics::default();
        assert_eq!(parse(&tags, &mut said)["nodes"], json!([]));
        let fragment = r#"{"nodes":[{"id":"a","label":"A"}],"edges":[]}"#;
        let answer = parse(&format!("{tags}\n{fragment}"), &mut said);
        assert_eq!(answer["nodes"][0]["id"], "a", "{answer}");
        let answer = parse(
            &format!("<think>{{\"nodes\":[]}}</think>{fragment}"),
            &mut said,
        );
        assert_eq!(answer["nodes"][0]["id"], "a", "{answer}");
    }
}

#[cfg(test)]
mod m2c_tests {
    use super::envelope_after_preamble;

    #[test]
    fn envelope_after_preamble_handles_large_preamble_in_linear_time() {
        let mut payload = "ignored noise without braces\n".repeat(4000);
        payload.push_str(
            r#"{"type":"result","result":"{\"nodes\":[],\"edges\":[],\"hyperedges\":[]}"}"#,
        );
        let parsed = envelope_after_preamble(&payload).expect("envelope parsed");
        assert_eq!(parsed["type"], "result");
    }
}
