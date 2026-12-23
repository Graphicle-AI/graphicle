//! A document over the character cap reaches the model in slices, and a slice
//! the model cannot finish is cut in two. A credential that such a cut splits
//! has no shape of its own in the second part; it is masked all the same.
use graphicle::file_slice::{FileSlice, SourceTextCache, Unit};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

fn prompt(root: &Path, units: &[Unit]) -> String {
    let v: Value = graphicle::dispatch(
        &json!({"operation": "llm", "function": "_read_files", "root": root, "units": units}),
    )
    .unwrap();
    v.get("value")
        .and_then(Value::as_str)
        .or_else(|| v.as_str())
        .unwrap()
        .to_string()
}

fn key_body() -> Vec<String> {
    (0..24)
        .map(|i| format!("{i:02}{}", "Kq7mZx9wPb".repeat(7)))
        .collect()
}

#[test]
fn the_second_half_of_a_bisected_private_key_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let body = key_body();
    let text = format!(
        "intro line\n-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\noutro line\n",
        body.join("\n")
    );
    let path = root.join("runbook.md");
    std::fs::write(&path, &text).unwrap();
    let whole = FileSlice::new(path, 0, text.chars().count() as i64, 0, 1);
    let (a, b) = SourceTextCache::default().bisect_slice(&whole).unwrap();
    let cut = a.end() as usize;
    assert!(
        text[..cut].contains("BEGIN PRIVATE KEY") && text[cut..].contains(&body[20]),
        "the cut is inside the key"
    );
    for (slice, kept, part) in [
        (a, "intro line", &text[..cut]),
        (b, "outro line", &text[cut..]),
    ] {
        let out = prompt(&root, &[Unit::Slice(slice)]);
        for line in &body {
            assert!(!out.contains(line.as_str()), "{out}");
        }
        assert!(out.contains(kept) && out.contains("[redacted]"), "{out}");
        assert!(out.contains(&format!("{:x}", Sha256::digest(part.as_bytes()))));
    }
}

#[test]
fn a_slice_inside_a_private_key_is_all_masked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let body = key_body();
    let text = format!(
        "-----BEGIN PGP PRIVATE KEY BLOCK-----\nVersion: 2\n\n{}\n",
        body.join("\n")
    );
    let path = root.join("key.txt");
    std::fs::write(&path, &text).unwrap();
    let out = prompt(&root, &[Unit::Slice(FileSlice::new(path, 200, 700, 1, 3))]);
    assert!(!out.contains("Kq7mZx9wPb"), "{out}");
    assert!(out.contains("[redacted]"), "{out}");
}

#[test]
fn a_token_at_the_character_cap_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let text = format!("{} {token} end\n", "x".repeat(19_979));
    let path = root.join("notes.adoc");
    std::fs::write(&path, &text).unwrap();
    let out = prompt(&root, &[Unit::Path(path.clone())]);
    assert!(!out.contains("ghp_abcdefghijklmno"), "{}", &out[19_900..]);
    // The same token cut by a slice on one line.
    for (start, end) in [(0, 19_995), (19_995, 20_030)] {
        let out = prompt(
            &root,
            &[Unit::Slice(FileSlice::new(path.clone(), start, end, 0, 2))],
        );
        assert!(!out.contains("ghp_abcdefg") && !out.contains("nopqrstuvw"));
    }
}

#[test]
fn text_after_a_header_named_in_prose_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let text = format!(
        "A key starts with -----BEGIN PRIVATE KEY----- on its own line.\n{}The second part is plain prose.\n",
        "Filler prose with several words.\n".repeat(20)
    );
    let path = root.join("format.md");
    std::fs::write(&path, &text).unwrap();
    let out = prompt(
        &root,
        &[Unit::Slice(FileSlice::new(
            path,
            300,
            text.len() as i64,
            1,
            2,
        ))],
    );
    assert!(out.contains("The second part is plain prose."), "{out}");
    assert!(!out.contains("[redacted]"), "{out}");
}

#[test]
fn an_empty_file_or_slice_is_not_called_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let empty = root.join("empty.md");
    std::fs::write(&empty, "").unwrap();
    let short = root.join("short.md");
    std::fs::write(&short, "hello world").unwrap();
    for unit in [
        Unit::Path(empty),
        Unit::Slice(FileSlice::new(short, 50, 80, 1, 2)),
    ] {
        let out = prompt(&root, &[unit]);
        assert!(!out.contains("[redacted]"), "{out}");
    }
}
