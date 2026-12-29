#!/usr/bin/env python3
"""Retain two grammars whose published crates have a fault in the scanner's
saved state: vendor/tree-sitter-dm and vendor/tree-sitter-ruby.

Each file is the published crate's (its archive's SHA-256 is pinned below),
except grammar/scanner.c, to which the patch beside it is applied with exact
context. The patches are written here, so that this tool alone gives back the
folders. `cargo test` checks the result against SOURCE.json
(tests/patched_grammars.rs).

usage: vendor_patched_grammars.py   (downloads, or reads Cargo's cache)
"""
import hashlib
import io
import json
import os
import tarfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
HEADERS = ["alloc.h", "array.h", "parser.h"]

DM_PATCH = """\
--- a/src/scanner.c
+++ b/src/scanner.c
@@ -512,8 +512,10 @@
   size += delimiter_count;
 
   uint32_t iter = 1;
+  // Two bytes are written per iteration, so the guard must reserve two.
+  // `size < BUFFER_SIZE` lets the second byte land one past the end.
   for (; iter < scanner->indents.size &&
-         size < TREE_SITTER_SERIALIZATION_BUFFER_SIZE;
+         size + 2 <= TREE_SITTER_SERIALIZATION_BUFFER_SIZE;
        ++iter) {
     uint16_t indent_value = *array_get(&scanner->indents, iter);
     buffer[size++] = (char)(indent_value & 0xFF);
"""
RUBY_PATCH = """\
--- a/src/scanner.c
+++ b/src/scanner.c
@@ -107,13 +107,14 @@
     buffer[size++] = (char)scanner->open_heredocs.size;
     for (uint32_t i = 0; i < scanner->open_heredocs.size; i++) {
         Heredoc *heredoc = array_get(&scanner->open_heredocs, i);
-        if (size + 2 + heredoc->word.size >= TREE_SITTER_SERIALIZATION_BUFFER_SIZE) {
+        if (size + 3 + sizeof(uint32_t) + heredoc->word.size >= TREE_SITTER_SERIALIZATION_BUFFER_SIZE) {
             return 0;
         }
         buffer[size++] = (char)heredoc->end_word_indentation_allowed;
         buffer[size++] = (char)heredoc->allows_interpolation;
         buffer[size++] = (char)heredoc->started;
-        buffer[size++] = (char)heredoc->word.size;
+        memcpy(&buffer[size], &heredoc->word.size, sizeof(uint32_t));
+        size += sizeof(uint32_t);
         memcpy(&buffer[size], heredoc->word.contents, heredoc->word.size);
         size += heredoc->word.size;
     }
@@ -149,7 +150,9 @@
         heredoc.started = buffer[size++];
 
         heredoc.word = (String)array_new();
-        uint8_t word_length = buffer[size++];
+        uint32_t word_length;
+        memcpy(&word_length, &buffer[size], sizeof(uint32_t));
+        size += sizeof(uint32_t);
         array_reserve(&heredoc.word, word_length);
         memcpy(heredoc.word.contents, &buffer[size], word_length);
         heredoc.word.size = word_length;
"""
SPECS = {
    "dm": {
        "version": "0.25.1",
        "sha256": "6e7cb9dcfcd10c84ec03e3a0717a1d6fc7d6454ae5e54d03e3b17cc25564e4f6",
        "patch": ("serialize-buffer-overflow.patch", DM_PATCH),
        "patch_source": "as tree-sitter-language-pack 1.20.0, patches/python/serialize-buffer-overflow.patch (MIT), for the Python scanner this one was made from",
        "note": "crates.io tree-sitter-dm 0.25.1. Every file is the crate's except grammar/scanner.c, which carries the patch: its serializer wrote two bytes per indent level under `size < TREE_SITTER_SERIALIZATION_BUFFER_SIZE`, one byte past the 1,024-byte buffer on a deep indent stack with an odd number of open string delimiters.",
        "repo": "https://github.com/FeudeyTF/tree-sitter-dm",
        "rev": "8e2b7af2a88ba19ad7a6dbe761334d1c7f27461c",
    },
    "ruby": {
        "version": "0.23.1",
        "sha256": "be0484ea4ef6bb9c575b4fdabde7e31340a8d2dbc7d52b321ac83da703249f95",
        "patch": ("heredoc-word-length.patch", RUBY_PATCH),
        "patch_source": "tree-sitter-ruby ad907a69da0c8a4f7a943a7fe012712208da6dee (MIT), src/scanner.c, whose parser has the same tables; no release holds it",
        "note": "crates.io tree-sitter-ruby 0.23.1. Every file is the crate's except grammar/scanner.c, which carries the patch, and LICENSE, which the crate leaves out: it is the repository's. The serializer kept the length of a heredoc word in one byte beside the whole word, so a word of 256 characters or more failed the assertion that ends the deserializer.",
        "repo": "https://github.com/tree-sitter/tree-sitter-ruby",
        "rev": "71bd32fb7607035768799732addba884a37a6210",
    },
}


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def archive(name, version, sha256):
    """The published crate, from Cargo's cache when it is there."""
    file = f"{name}-{version}.crate"
    cache = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry/cache"
    cached = next(iter(sorted(cache.glob(f"*/{file}"))), None)
    url = f"https://static.crates.io/crates/{name}/{file}"
    data = cached.read_bytes() if cached else urllib.request.urlopen(url, timeout=60).read()
    assert digest(data) == sha256, file
    return url, tarfile.open(fileobj=io.BytesIO(data))


def patched(text, patch):
    """`text` with every hunk of `patch` applied, its context matched once."""
    for hunk in patch.split("\n@@ ")[1:]:
        lines = hunk.split("\n")[1:]
        if lines[-1] == "":
            lines.pop()
        before = "\n".join(line[1:] for line in lines if line[0] in " -") + "\n"
        after = "\n".join(line[1:] for line in lines if line[0] in " +") + "\n"
        assert text.count(before) == 1, hunk
        text = text.replace(before, after)
    return text


HARDENING = "scanner-hardening.patch"


def harden(target, scanner, files, note):
    """Apply the folder's own `scanner-hardening.patch` to the published
    `scanner` just written there. Gives the entries for SOURCE.json: `files`
    gets both checksums, and `note` says what the patch does."""
    patch = (target / HARDENING).read_text(encoding="utf-8")
    published = (target / scanner).read_bytes()
    blob = patched(published.decode(), patch).encode()
    (target / scanner).write_bytes(blob)
    files[scanner] = digest(blob)
    files[HARDENING] = digest(patch.encode())
    return {
        "patched": {
            scanner: {
                "upstream_sha256": digest(published),
                "patch": HARDENING,
                "patch_sha256": digest(patch.encode()),
                "patch_source": "written for this repository",
            }
        },
        "note": note,
    }


def main():
    for language, spec in SPECS.items():
        name = f"tree-sitter-{language}"
        target = ROOT / "vendor" / name
        url, crate = archive(name, spec["version"], spec["sha256"])
        files = {}

        def save(relative, blob):
            path = target / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(blob)
            files[relative] = digest(blob)

        def member(relative):
            return crate.extractfile(f"{name}-{spec['version']}/{relative}").read()

        if language == "ruby":
            licence = next((ROOT.parent / "graphicle-memory/licenses/grammars").glob("tree-sitter__tree-sitter-ruby__*.txt"))
            save("LICENSE", licence.read_bytes())
        else:
            save("LICENSE", member("LICENSE"))
        save("grammar/parser.c", member("src/parser.c"))
        published = member("src/scanner.c")
        patch_name, patch = spec["patch"]
        save("grammar/scanner.c", patched(published.decode(), patch).encode())
        for header in HEADERS:
            save(f"grammar/tree_sitter/{header}", member(f"src/tree_sitter/{header}"))
        save(patch_name, patch.encode())
        receipt = {
            "url": url,
            "sha256": spec["sha256"],
            "files": dict(sorted(files.items())),
            "patched": {
                "grammar/scanner.c": {
                    "upstream_sha256": digest(published),
                    "patch": patch_name,
                    "patch_sha256": digest(patch.encode()),
                    "patch_source": spec["patch_source"],
                }
            },
            "note": spec["note"],
            "grammar": {"repo": spec["repo"], "version": spec["version"], "rev": spec["rev"]},
        }
        (target / "SOURCE.json").write_text(json.dumps(receipt, indent=2) + "\n")
        print(f"{name} {spec['version']}: {len(files)} files")


if __name__ == "__main__":
    main()
