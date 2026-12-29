//! Regression tests for Milestone M2a:
//! - Vendored C tree-sitter scanners (sql, r, erlang, kotlin, hcl, python, php)
//! - vtab randomized hashing, caps, Attributes spill/reclaim, EdgeKey/Rec fallback
//! - Snapshot rejection without vtab leaks
//! - grammar_packs fail-closed verification, O_NOFOLLOW/mode checks, and unlocked error handling

use graphicle::extract::extract_file;
use graphicle::extract_languages::normalize_kotlin_explicit_backing_fields;
use graphicle::grammar_packs;
use graphicle::graph::{EdgeKey, Graph};
use graphicle::record::Attributes;
use graphicle::resolver_registry::Rec;
use graphicle::serve_search::SearchIndex;
use graphicle::snapshot;
use graphicle::vtab;
use serde_json::{Map, Value, json};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

static VTAB_LOCK: Mutex<()> = Mutex::new(());
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&'static str, Option<&std::ffi::OsStr>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for &(key, val) in pairs {
            saved.push((key, std::env::var_os(key)));
            // SAFETY: callers hold `ENV_LOCK`, serializing environment mutations
            // within this test binary.
            unsafe {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, val) in self.saved.drain(..).rev() {
            // SAFETY: callers hold `ENV_LOCK`.
            unsafe {
                match val {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

fn write_file(dir: &Path, name: &str, contents: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path
}

fn pack_filename(pack: &str) -> String {
    let ext = if cfg!(target_os = "windows") {
        "dll"
    } else if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    format!("{pack}.{ext}")
}

#[test]
fn vendored_sql_scanner_handles_long_tags_and_unclosed_dollar_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    // Valid dollar-quoted function parses cleanly.
    let valid = write_file(
        &root,
        "valid.sql",
        "CREATE FUNCTION f() RETURNS text LANGUAGE sql AS $body$ SELECT 'ok'; $body$;\n",
    );
    let out = extract_file(&valid, Some(&root));
    assert!(out.get("nodes").is_some(), "expected nodes in {out}");

    // Huge dollar tag (>1024 serialization cap and >64 KiB tag cap) must neither
    // hang quadratically nor crash/leak.
    let long_tag = format!("${}$", "t".repeat(70_000));
    let long_sql = format!("SELECT {long_tag} body {long_tag};\n");
    let huge = write_file(&root, "long_tag.sql", &long_sql);
    let start = Instant::now();
    let _ = extract_file(&huge, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "long SQL dollar tag took too long: {:?}",
        start.elapsed()
    );

    // Many unclosed distinct dollar tags must finish linearly, not O(N^2).
    let mut unclosed = String::new();
    for i in 0..2000 {
        unclosed.push_str(&format!("$tag{i}$ "));
    }
    let unclosed_path = write_file(&root, "unclosed.sql", &unclosed);
    let start = Instant::now();
    let _ = extract_file(&unclosed_path, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "unclosed SQL dollar tags took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn vendored_r_scanner_avoids_quadratic_unclosed_raw_string_rescan() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    let valid = write_file(
        &root,
        "valid.R",
        "f <- function() {\n  x <- r\"--(hello)--\"\n  x\n}\n",
    );
    let out = extract_file(&valid, Some(&root));
    assert!(out.get("nodes").is_some(), "expected nodes in {out}");

    // Repeated identical unclosed openers + large tail (hits exact memo).
    let mut repeated = "r\"( ".repeat(500);
    repeated.push_str(&" ".repeat(64_000));
    let bad1 = write_file(&root, "unclosed_same.R", &repeated);
    let start = Instant::now();
    let _ = extract_file(&bad1, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "repeated unclosed R raw strings took too long: {:?}",
        start.elapsed()
    );

    // Distinct hyphen counts + large tail (hits EOF fail budget).
    let mut distinct = String::new();
    for i in 1..=500 {
        distinct.push_str("r\"");
        for _ in 0..(i % 64) {
            distinct.push('-');
        }
        distinct.push_str("( ");
    }
    distinct.push_str(&" ".repeat(64_000));
    let bad2 = write_file(&root, "unclosed_distinct.R", &distinct);
    let start = Instant::now();
    let _ = extract_file(&bad2, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "distinct unclosed R raw strings took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn vendored_erlang_scanner_avoids_quadratic_rescan_and_uint16_wrap() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    let valid = write_file(
        &root,
        "valid.erl",
        "-module(m).\n-export([f/0]).\nf() ->\n  \"\"\"\n  hello\n  \"\"\".\n",
    );
    let out = extract_file(&valid, Some(&root));
    assert!(out.get("nodes").is_some(), "expected nodes in {out}");

    // Repeated unclosed triple-quoted strings + large tail must not rescan O(N^2).
    let mut repeated = "a,\"\"\"\n\"".repeat(500);
    repeated.push_str(&" ".repeat(64_000));
    let bad_tq = write_file(&root, "unclosed.erl", &repeated);
    let start = Instant::now();
    let _ = extract_file(&bad_tq, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "unclosed Erlang triple-quoted strings took too long: {:?}",
        start.elapsed()
    );

    // >65536 quotes must not wrap uint16_t delimiter_count.
    let quotes = "\"".repeat(65_540);
    let huge_quotes =
        format!("-module(q).\n-export([f/0]).\nf() ->\n  {quotes}\nhello\n{quotes}.\n");
    let wrap_path = write_file(&root, "wrap.erl", &huge_quotes);
    let start = Instant::now();
    let out = extract_file(&wrap_path, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "huge Erlang quote run took too long: {:?}",
        start.elapsed()
    );
    assert!(
        out["nodes"]
            .as_array()
            .is_some_and(|nodes| !nodes.is_empty()),
        "expected clean extraction for >65536-quote Erlang TQ_STRING, got: {out}"
    );
}

#[test]
fn vendored_kotlin_scanner_handles_at_without_newline_and_unclosed_comments() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    // Direct call without trailing '\n' used to infinite-loop in case '@'.
    let start = Instant::now();
    let _ = normalize_kotlin_explicit_backing_fields(b"class C { @Anno");
    let _ = normalize_kotlin_explicit_backing_fields(b"class C { @Anno(");
    assert!(start.elapsed() < Duration::from_secs(10));

    let valid = write_file(
        &root,
        "valid.kt",
        "/* outer /* inner */ outer */\nclass Greeter { fun hi() = 1 }\n",
    );
    let out = extract_file(&valid, Some(&root));
    assert!(out.get("nodes").is_some(), "expected nodes in {out}");

    // Repeated unclosed block comments + large tail must finish linearly.
    let mut unclosed = "/* ".repeat(500);
    unclosed.push_str(&" ".repeat(64_000));
    let bad = write_file(&root, "unclosed.kt", &unclosed);
    let start = Instant::now();
    let _ = extract_file(&bad, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "unclosed Kotlin block comments took too long: {:?}",
        start.elapsed()
    );

    // Nested unclosed comments + large tail with a single closing token.
    let mut nested = "/* ".repeat(500);
    nested.push_str(&" ".repeat(64_000));
    nested.push_str(" */");
    let bad_nested = write_file(&root, "nested.kt", &nested);
    let start = Instant::now();
    let _ = extract_file(&bad_nested, Some(&root));
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "nested unclosed Kotlin comments took too long: {:?}",
        start.elapsed()
    );
}

#[test]
fn vendored_hcl_python_php_scanners_handle_large_and_edge_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();

    // HCL huge heredoc identifier exceeding cap.
    let hcl_id = "A".repeat(8192);
    let hcl_src = format!("locals {{\n  x = <<{hcl_id}\nhello\n{hcl_id}\n}}\n");
    let hcl_path = write_file(&root, "main.tf", &hcl_src);
    let _ = extract_file(&hcl_path, Some(&root));

    // Python >65536 leading spaces must saturate uint16 indent_length cleanly.
    let py_src = format!("def ok():\n    return 1\n{}\nx = 2\n", " ".repeat(70_000));
    let py_path = write_file(&root, "huge_indent.py", &py_src);
    let _ = extract_file(&py_path, Some(&root));

    // PHP heredocs with syntax errors / GLR backtracking must not leak or assert.
    let php_src = "<?php\n$a = <<<END\nhello $x\nEND;\n$b = <<<'NOW'\nworld\nNOW;\n";
    let php_path = write_file(&root, "heredoc.php", php_src);
    let out = extract_file(&php_path, Some(&root));
    assert!(out.get("nodes").is_some(), "expected nodes in {out}");
}

#[test]
fn vtab_caps_attributes_spill_edge_key_and_rec_set_str_fallback() {
    let _guard = VTAB_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let before = vtab::stats();

    let huge = "z".repeat(16_384);
    assert_eq!(
        vtab::intern(Value::String(huge.clone())),
        Err(Value::String(huge.clone()))
    );
    assert_eq!(vtab::intern_ref(&Value::String(huge.clone())), None);
    assert_eq!(vtab::try_intern_str(&huge), None);
    // Rejecting >8 KiB scalar must not grow the static vtab table.
    assert_eq!(vtab::stats().values, before.values);
    assert_eq!(vtab::stats().text_bytes, before.text_bytes);

    // Attributes::insert and ValueMut spill >8 KiB scalars into Extra::complex
    // and reclaim on Drop without growing vtab.
    {
        let mut attrs = Attributes::new();
        attrs.insert("big".into(), Value::String(huge.clone()));
        assert_eq!(attrs.get("big"), Some(&Value::String(huge.clone())));
        let mut big2 = huge.clone();
        big2.push('!');
        *attrs.get_mut("big").unwrap() = Value::String(big2.clone());
        assert_eq!(attrs.get("big"), Some(&Value::String(big2.clone())));
        attrs.rec_set_str("big_rec", &huge);
        assert_eq!(attrs.rec_get("big_rec"), Some(&Value::String(huge.clone())));
        let round: Map<String, Value> = attrs.to_map();
        assert_eq!(round.get("big"), Some(&Value::String(big2)));
        assert_eq!(round.get("big_rec"), Some(&Value::String(huge.clone())));
    }
    assert_eq!(vtab::stats().values, before.values);

    // EdgeKey falls back to Owned for oversized scalars, while rejecting arrays/objects.
    let k1 = EdgeKey::new(Value::String(huge.clone())).unwrap();
    let k2 = EdgeKey::of(&Value::String(huge.clone())).unwrap();
    assert_eq!(k1, k2);
    assert_eq!(&*k1, &Value::String(huge.clone()));
    assert_eq!(k1.to_value(), Value::String(huge.clone()));
    assert_eq!(Value::from(k1.clone()), Value::String(huge));
    assert!(EdgeKey::new(json!([1, 2])).is_err());
    assert!(EdgeKey::new(json!({"k": 1})).is_err());
    assert_eq!(EdgeKey::of(&json!([1, 2])), None);
    assert_eq!(vtab::stats().values, before.values);
}

#[test]
fn rejected_snapshot_does_not_leak_strings_into_vtab() {
    let _guard = VTAB_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

    let mut graph = Graph::new(true, true);
    let mut n0_attrs = Map::new();
    n0_attrs.insert("label".into(), json!("m2a-snapshot-sentinel-AAAA"));
    graph.add_node(json!("n0"), n0_attrs).unwrap();
    graph.add_node(json!("n1"), Map::new()).unwrap();
    let mut e_attrs = Map::new();
    e_attrs.insert("relation".into(), json!("m2a-edge-sentinel-XXXX"));
    graph
        .add_edge(json!("n0"), json!("n1"), Some(json!("k1")), e_attrs)
        .unwrap();
    let index = SearchIndex::new(&graph);
    let mut encoded = snapshot::to_bytes(b"m2a-key", &graph, &index);

    // Replace the sentinel strings in the snapshot's string table with fresh
    // strings that do NOT exist in `vtab`, then truncate the trailing bytes so
    // decoding succeeds through nodes/edges and fails afterward.
    let replace_bytes = |buf: &mut [u8], needle: &[u8], repl: &[u8]| {
        assert_eq!(needle.len(), repl.len());
        let pos = buf
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("sentinel present in encoded snapshot");
        buf[pos..pos + needle.len()].copy_from_slice(repl);
    };
    replace_bytes(
        &mut encoded,
        b"m2a-snapshot-sentinel-AAAA",
        b"m2a-snapshot-sentinel-BBBB",
    );
    replace_bytes(
        &mut encoded,
        b"m2a-edge-sentinel-XXXX",
        b"m2a-edge-sentinel-YYYY",
    );

    // Flip the edge index inside the `incoming` adjacency chunk (immediately
    // following `adjacency`) so `Decoder::new`, node decode, and edge decode all
    // succeed and `Neighbors::read_snapshot` fails on `edge index >= m`.
    let adj_and_inc = [0x01u8, 0x01, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00];
    let edge_sentinel_pos = encoded
        .windows(b"m2a-edge-sentinel-YYYY".len())
        .position(|w| w == b"m2a-edge-sentinel-YYYY")
        .unwrap();
    let rel_pos = encoded[edge_sentinel_pos..]
        .windows(adj_and_inc.len())
        .position(|w| w == adj_and_inc)
        .expect("adjacency + incoming chunks present after string table");
    encoded[edge_sentinel_pos + rel_pos + adj_and_inc.len() - 1] = 0x01;

    let before_values = vtab::stats().values;
    let decoded = snapshot::from_bytes(&encoded, b"m2a-key").expect("key header matches");
    assert!(
        decoded.is_err(),
        "corrupted incoming edge index must be rejected"
    );
    assert_eq!(
        vtab::stats().values,
        before_values,
        "rejected snapshot leaked strings into vtab"
    );
}

#[test]
fn grammar_packs_fail_closed_and_do_not_cache_errors() {
    let _env_lock = ENV_LOCK.lock().unwrap_or_else(PoisonError::into_inner);

    // Unknown symbol returns Err and never caches a poison failure.
    assert!(grammar_packs::load("tree_sitter_nonexistent").is_err());
    assert!(grammar_packs::load("tree_sitter_nonexistent").is_err());

    let dir = tempfile::tempdir().unwrap();
    let pack_name = pack_filename("zig");
    let pack_path = dir.path().join(&pack_name);
    let payload = b"not a real shared library";
    fs::write(&pack_path, payload).unwrap();

    // Even with a matching co-located manifest.json, unsigned manifests must
    // be refused when GRAPHICLE_GRAMMAR_UNVERIFIED is unset.
    let manifest_json = serde_json::json!({
        "packs": {
            "zig": {
                "file": pack_name,
                "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
            }
        }
    });
    fs::write(dir.path().join("manifest.json"), manifest_json.to_string()).unwrap();

    {
        let _env = EnvGuard::set(&[
            ("GRAPHICLE_GRAMMAR_DIR", Some(dir.path().as_os_str())),
            ("GRAPHICLE_GRAMMAR_UNVERIFIED", None),
        ]);
        let err = grammar_packs::load("tree_sitter_zig").unwrap_err();
        assert!(
            err.contains("unverified") || err.contains("GRAPHICLE_PACK_DIGESTS"),
            "unexpected error: {err}"
        );
    }

    // Even with GRAPHICLE_GRAMMAR_UNVERIFIED=1, symlinks must be refused.
    #[cfg(unix)]
    {
        let sym_dir = tempfile::tempdir().unwrap();
        let real_target = dir.path().join(&pack_name);
        let sym_pack = sym_dir.path().join(&pack_name);
        std::os::unix::fs::symlink(&real_target, &sym_pack).unwrap();
        let _env = EnvGuard::set(&[
            ("GRAPHICLE_GRAMMAR_DIR", Some(sym_dir.path().as_os_str())),
            (
                "GRAPHICLE_GRAMMAR_UNVERIFIED",
                Some(std::ffi::OsStr::new("1")),
            ),
        ]);
        let err = grammar_packs::load("tree_sitter_zig").unwrap_err();
        assert!(
            err.contains("cannot open grammar pack"),
            "expected symlink O_NOFOLLOW refusal, got: {err}"
        );
    }

    // World/group-writable pack file must be refused on Unix even in unverified mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&pack_path, fs::Permissions::from_mode(0o666)).unwrap();
        let _env = EnvGuard::set(&[
            ("GRAPHICLE_GRAMMAR_DIR", Some(dir.path().as_os_str())),
            (
                "GRAPHICLE_GRAMMAR_UNVERIFIED",
                Some(std::ffi::OsStr::new("1")),
            ),
        ]);
        let err = grammar_packs::load("tree_sitter_zig").unwrap_err();
        assert!(
            err.contains("refusing writable grammar pack"),
            "expected mode refusal, got: {err}"
        );
        fs::set_permissions(&pack_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}
