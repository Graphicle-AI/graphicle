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

/// Every place a two-part cut can fall in a line with a credential: neither
/// part shows any of it, also where the cut takes away only the `Bearer `,
/// the `://` or the `@host` that gives it its shape.
#[test]
fn no_cut_of_a_line_shows_a_credential() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for (name, text, secret) in [
        (
            "url.md",
            "see https://admin:hunter2@example.com/x now\n",
            "hunter2",
        ),
        (
            "empty-user.md",
            "see redis://:hunter2@é.example/0 now\n",
            "hunter2",
        ),
        (
            "bearer.md",
            "Authorization: Bearer secrettoken1234567890 now\n",
            "secrettoken1234567890",
        ),
    ] {
        let path = root.join(name);
        std::fs::write(&path, text).unwrap();
        let length = text.chars().count() as i64;
        for cut in 1..length {
            for (start, end) in [(0, cut), (cut, length)] {
                let out = prompt(
                    &root,
                    &[Unit::Slice(FileSlice::new(path.clone(), start, end, 0, 2))],
                );
                // Any four characters in a row of the credential count. The
                // first line holds the path and a hash of the text.
                let (_, body) = out.split_once('\n').unwrap();
                let shown = secret
                    .as_bytes()
                    .windows(4)
                    .any(|w| body.contains(std::str::from_utf8(w).unwrap()));
                assert!(!shown, "{name} {start}..{end}: {out}");
            }
        }
        let out = prompt(&root, &[Unit::Path(path)]);
        assert!(out.contains("now") && !out.contains(secret), "{out}");
    }
}

#[test]
fn a_long_token_cut_in_its_middle_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("token.md");
    std::fs::write(&path, format!("Bearer {}\n", "Ab3".repeat(3_000))).unwrap();
    let out = prompt(
        &root,
        &[Unit::Slice(FileSlice::new(path, 5_000, 6_000, 1, 3))],
    );
    assert!(!out.contains("Ab3Ab3"), "{out}");
}

#[test]
fn a_cut_off_key_after_a_header_named_in_prose_is_masked() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let body = key_body();
    let text = format!(
        "Keys start with -----BEGIN RSA PRIVATE KEY----- here.\nSome prose.\n-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n",
        body.join("\n")
    );
    let path = root.join("cut.md");
    std::fs::write(&path, &text).unwrap();
    let start = text.find(&body[2]).unwrap() as i64;
    let out = prompt(
        &root,
        &[Unit::Slice(FileSlice::new(path, start, start + 400, 1, 3))],
    );
    assert!(!out.contains("Kq7mZx9wPb"), "{out}");
}

#[test]
fn prose_between_a_named_key_header_and_a_certificate_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let text = "A header reads -----BEGIN PRIVATE KEY----- in full.\nNormal document text.\n-----END CERTIFICATE-----\nThe end.\n";
    let path = root.join("certificate.md");
    std::fs::write(&path, text).unwrap();
    let start = text.find("Normal").unwrap() as i64;
    let out = prompt(
        &root,
        &[Unit::Slice(FileSlice::new(
            path,
            start,
            text.len() as i64,
            1,
            2,
        ))],
    );
    assert!(out.contains("Normal document text."), "{out}");
}
