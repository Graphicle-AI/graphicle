//! The DM and Ruby grammars the engine links are the published crates'
//! (`tree-sitter-dm` 0.25.1, `tree-sitter-ruby` 0.23.1), vendored with one
//! fix each to the state their external scanners save: DM's wrote one byte
//! past the runtime's buffer on a deeply indented file, and Ruby's kept the
//! length of a heredoc word in one byte. These tests pin the vendored files,
//! and parse the files that the published scanners end the process on. The
//! SQL, HCL, R, Erlang, Kotlin and PHP grammars are pinned the same way; their
//! scanners carry checks of allocations and saved state and limits on
//! repeated searches.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn vendor(grammar: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vendor")
        .join(format!("tree-sitter-{grammar}"))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `text` with every hunk of `patch` taken back.
fn without(text: &str, patch: &str) -> String {
    let mut text = text.to_string();
    for hunk in patch.split("\n@@ ").skip(1) {
        let (mut before, mut after) = (String::new(), String::new());
        for line in hunk.lines().skip(1) {
            let (sign, line) = line.split_at(1);
            if sign != "+" {
                before.push_str(line);
                before.push('\n');
            }
            if sign != "-" {
                after.push_str(line);
                after.push('\n');
            }
        }
        assert_eq!(text.matches(&after).count(), 1, "{hunk}");
        text = text.replacen(&after, &before, 1);
    }
    text
}

/// Every vendored file is the one `SOURCE.json` records, and undoing the
/// recorded patch gives back the published crate's scanner.
#[test]
fn the_vendored_grammars_are_the_published_ones_plus_their_patches() {
    for (grammar, scanner, parser) in [
        ("dm", "grammar/scanner.c", "grammar/parser.c"),
        ("ruby", "grammar/scanner.c", "grammar/parser.c"),
        ("erlang", "grammar/scanner.c", "grammar/parser.c"),
        ("hcl", "grammar/scanner.c", "grammar/parser.c"),
        ("kotlin", "src/scanner.c", "src/parser.c"),
        ("php", "common/scanner.h", "php/src/parser.c"),
        ("r", "grammar/scanner.c", "grammar/parser.c"),
        ("sql", "grammar/scanner.c", "grammar/parser.c"),
    ] {
        let folder = vendor(grammar);
        let source: Value =
            serde_json::from_slice(&std::fs::read(folder.join("SOURCE.json")).unwrap()).unwrap();
        let files = source["files"].as_object().unwrap();
        assert!(files.contains_key(parser) && files.contains_key("LICENSE"));
        for (name, digest) in files {
            let bytes = std::fs::read(folder.join(name)).unwrap();
            assert_eq!(sha256(&bytes), digest.as_str().unwrap(), "{grammar} {name}");
        }
        let patched = &source["patched"][scanner];
        let patch =
            std::fs::read_to_string(folder.join(patched["patch"].as_str().unwrap())).unwrap();
        assert_eq!(
            files[patched["patch"].as_str().unwrap()],
            patched["patch_sha256"],
            "{grammar}"
        );
        let scanner = std::fs::read_to_string(folder.join(scanner)).unwrap();
        assert_eq!(
            sha256(without(&scanner, &patch).as_bytes()),
            patched["upstream_sha256"].as_str().unwrap(),
            "{grammar}"
        );
    }
}

/// The published crates are not in the engine's lock: no build links them.
#[test]
fn the_lock_holds_only_the_vendored_grammars() {
    let lock =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock")).unwrap();
    for grammar in ["dm", "ruby"] {
        assert!(!lock.contains(&format!("name = \"tree-sitter-{grammar}\"")));
        let vendored = format!("name = \"graphicle-tree-sitter-{grammar}\"");
        assert_eq!(lock.matches(&vendored).count(), 1);
    }
}

fn parse(language: tree_sitter::Language, source: &str) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&language).unwrap();
    parser.parse(source, None).unwrap()
}

#[cfg(feature = "grammar-dm")]
#[test]
fn a_deeply_indented_dm_file_parses_to_its_end() {
    for levels in [500, 505, 509, 510, 511, 512, 600] {
        let mut source = "/proc/f()\n".to_string();
        for depth in 1..levels {
            source.push_str(&format!("{}if(x)\n", " ".repeat(depth)));
        }
        source.push_str(&format!("{}y = \"z\"\n", " ".repeat(levels)));
        let tree = parse(tree_sitter_dm::LANGUAGE.into(), &source);
        assert_eq!(tree.root_node().end_byte(), source.len(), "{levels}");
    }
}

/// A heredoc word of any length keeps its state between tokens: up to what
/// the buffer holds the heredoc is read as one, and a longer word, whose
/// state is dropped, still parses to the end of the file.
#[test]
fn a_long_heredoc_word_parses_to_the_end_of_the_file() {
    for size in [
        1, 100, 255, 256, 257, 300, 1000, 1010, 1014, 1015, 1016, 1020, 5000,
    ] {
        let word = "A".repeat(size);
        let source = format!("x = <<{word}\nhi\n{word}\ny = 1\n");
        let tree = parse(tree_sitter_ruby::LANGUAGE.into(), &source);
        assert_eq!(tree.root_node().end_byte(), source.len(), "{size}");
        if size <= 1010 {
            assert!(!tree.root_node().has_error(), "{size}");
        }
        // Several at once fill the buffer to the last byte.
        let source = format!("f(<<{word}, <<B, <<CC, <<DDD)\nhi\n{word}\nB\nCC\nDDD\n");
        parse(tree_sitter_ruby::LANGUAGE.into(), &source);
    }
}
