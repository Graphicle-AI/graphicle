//! The tree-sitter runtime that the crates of this repository link is the
//! published one (0.25.10 for the engine's own lock, 0.27.0 for the memory
//! library and the program) with one change: what the paths of an ambiguous
//! text copy when it ends in an error has a limit. These tests pin the
//! vendored files and parse texts that took gigabytes without it.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const VERSIONS: [&str; 2] = ["0.25.10", "0.27.0"];

fn vendor(version: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("vendor")
        .join(format!("tree-sitter-{version}"))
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

/// Every vendored file is the one `SOURCE.json` records, nothing else is
/// there, and undoing the recorded patch gives back the published source.
#[test]
fn the_vendored_runtimes_are_the_published_ones_plus_their_patch() {
    fn list(folder: &Path, root: &Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                list(&path, root, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                found.push(name.replace('\\', "/"));
            }
        }
    }
    for version in VERSIONS {
        let folder = vendor(version);
        let source: Value =
            serde_json::from_slice(&std::fs::read(folder.join("SOURCE.json")).unwrap()).unwrap();
        let files = source["files"].as_object().unwrap();
        for (name, digest) in files {
            let bytes = std::fs::read(folder.join(name)).unwrap();
            assert_eq!(sha256(&bytes), digest.as_str().unwrap(), "{version} {name}");
        }
        let mut found = Vec::new();
        list(&folder, &folder, &mut found);
        found.retain(|name| name != "SOURCE.json");
        found.sort();
        assert_eq!(
            found,
            files.keys().cloned().collect::<Vec<_>>(),
            "{version}"
        );

        let patched = source["patched"].as_object().unwrap();
        assert_eq!(
            patched.keys().collect::<Vec<_>>(),
            ["Cargo.toml", "src/stack.c"],
            "{version}"
        );
        let stack = &patched["src/stack.c"];
        let patch = std::fs::read_to_string(folder.join(stack["patch"].as_str().unwrap())).unwrap();
        let text = std::fs::read_to_string(folder.join("src/stack.c")).unwrap();
        assert_eq!(
            sha256(without(&text, &patch).as_bytes()),
            stack["upstream_sha256"].as_str().unwrap(),
            "{version}"
        );
    }
}

/// No lock takes the published crate: a lock names its registry and its
/// checksum, and has neither for a folder.
#[test]
fn every_lock_takes_the_vendored_runtime() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (name, version) in [
        ("graphicle-graph", "0.25.10"),
        ("graphicle-memory", "0.27.0"),
        ("graphicle", "0.27.0"),
    ] {
        let lock = crates.join(name).join("Cargo.lock");
        // The published engine is one crate of the repository's three.
        let Ok(lock) = std::fs::read_to_string(&lock) else {
            continue;
        };
        let lock = lock.replace("\r\n", "\n");
        let entry = format!("name = \"tree-sitter\"\nversion = \"{version}\"\ndependencies = [");
        assert_eq!(lock.matches(&entry).count(), 1, "{name}");
        assert_eq!(
            lock.matches("name = \"tree-sitter\"\n").count(),
            1,
            "{name}"
        );
    }
}

/// Texts of a few hundred kilobytes in which every `<` may open a list of
/// types or compare two values, and which never close it.
#[test]
fn an_ambiguous_text_that_never_ends_takes_little_memory() {
    const CHILD: &str = "GRAPHICLE_TEST_AMBIGUOUS_TEXT";
    if std::env::var_os(CHILD).is_none() && cfg!(target_os = "linux") {
        // The same test again, in a process that gets 2 GiB at most.
        let status = std::process::Command::new("sh")
            .args(["-c", "ulimit -v 2000000; exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "an_ambiguous_text_that_never_ends_takes_little_memory",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success(), "{status:?}");
        return;
    }
    for (language, ends) in [
        (tree_sitter_java::LANGUAGE.into(), ["x\n", "x;\n"]),
        (tree_sitter_c_sharp::LANGUAGE.into(), ["x\n", "x;\n"]),
    ] {
        let language: tree_sitter::Language = language;
        for end in ends {
            let text = format!("{}{end}", "a<".repeat(20_000));
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&language).unwrap();
            // It is refused for its depth or its time, or gives a whole tree.
            if let Some(tree) = graphicle::extractors::base::parse(&mut parser, &text) {
                assert_eq!(tree.root_node().end_byte(), text.len());
            }
        }
    }
}
