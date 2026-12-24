#!/usr/bin/env python3
"""Retain the tree-sitter runtime with a limit for what its error recovery
copies: vendor/tree-sitter-0.25.10, which the engine's own lock pins, and
vendor/tree-sitter-0.27.0, which the memory library and the program need.

Each file is the published crate's (its archive's SHA-256 is pinned below),
except src/stack.c, to which the patch beside it is applied with exact
context, and Cargo.toml, without Clippy's lints of upstream's own checks. The patch
is written here, so that this tool alone gives back the folders. `cargo test`
checks the result against SOURCE.json (tests/patched_runtime.rs).

usage: vendor_tree_sitter.py   (downloads, or reads Cargo's cache)
"""
import json
from pathlib import Path

from vendor_patched_grammars import archive, digest, patched

ROOT = Path(__file__).resolve().parents[1]
PATCH_NAME = "copied-subtrees-limit.patch"
PATCH = """\
--- a/src/stack.c
+++ b/src/stack.c
@@ -11,6 +11,10 @@
 #define MAX_LINK_COUNT 8
 #define MAX_NODE_POOL_SIZE 50
 #define MAX_ITERATOR_COUNT 64
+// The most subtrees that one walk of the stack copies for the paths it splits
+// off. Without a limit a long ambiguous text that ends in an error takes
+// memory that grows with the square of its length.
+#define MAX_COPIED_SUBTREE_COUNT (1u << 22)
 
 #if defined _WIN32 && !defined __GNUC__
 #define forceinline __forceinline
@@ -339,6 +343,7 @@
     .is_pending = true,
   };
 
+  uint32_t copied_subtree_count = 0;
   bool include_subtrees = false;
   if (goal_subtree_count >= 0) {
     include_subtrees = true;
@@ -389,6 +394,9 @@
           if (self->iterators.size >= MAX_ITERATOR_COUNT) continue;
           link = node->links[j];
           StackIterator current_iterator = *array_get(&self->iterators, i);
+          uint32_t subtree_count = current_iterator.subtrees.size;
+          if (subtree_count > MAX_COPIED_SUBTREE_COUNT - copied_subtree_count) continue;
+          copied_subtree_count += subtree_count;
           array_push(&self->iterators, current_iterator);
           next_iterator = array_back(&self->iterators);
           ts_subtree_array_copy(next_iterator->subtrees, &next_iterator->subtrees);
"""
VERSIONS = {
    "0.25.10": "78f873475d258561b06f1c595d93308a7ed124d9977cb26b148c2084a4a3cc87",
    "0.27.0": "2038684e0058edba0d17302619f62eabce4a8e11c6ac59506996a8d79848851d",
}
# Written by Cargo or for upstream's own workspace.
LEFT_OUT = {"Cargo.lock", "Cargo.toml.orig", ".cargo_vcs_info.json"}


def without_clippy(manifest):
    """The manifest without the tables of Clippy's lints, which hold for the
    toolchain of upstream's own checks."""
    tables = manifest.split("\n[")
    kept = [table for table in tables if not table.startswith("lints.clippy")]
    return "\n[".join(kept)


# The licence is the runtime's in every version; the older crate leaves it out.
_, newest = archive("tree-sitter", "0.27.0", VERSIONS["0.27.0"])
LICENCE = newest.extractfile("tree-sitter-0.27.0/LICENSE").read()

for version, sha256 in VERSIONS.items():
    folder = f"tree-sitter-{version}"
    target = ROOT / "vendor" / folder
    url, crate = archive("tree-sitter", version, sha256)
    files, changed = {}, {}

    def save(relative, blob):
        path = target / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(blob)
        files[relative] = digest(blob)

    for entry in crate.getmembers():
        relative = entry.name.removeprefix(folder + "/")
        if not entry.isfile() or relative in LEFT_OUT:
            continue
        published = crate.extractfile(entry).read()
        blob = published
        if relative == "src/stack.c":
            blob = patched(published.decode(), PATCH).encode()
        elif relative == "Cargo.toml":
            blob = without_clippy(published.decode()).encode()
        if blob != published:
            changed[relative] = {"upstream_sha256": digest(published)}
        save(relative, blob)
    save("LICENSE", LICENCE)
    save(PATCH_NAME, PATCH.encode())
    changed["src/stack.c"] |= {"patch": PATCH_NAME, "patch_sha256": digest(PATCH.encode())}
    receipt = {
        "url": url,
        "sha256": sha256,
        "files": dict(sorted(files.items())),
        "patched": changed,
        "note": f"crates.io tree-sitter {version}. Every file is the crate's except src/stack.c, which carries the patch, and Cargo.toml, without Clippy's lints of upstream's own checks; LICENSE is the repository's. Each path that the walk of the parse stack split off copied all subtrees up to there, without a limit for all of them.",
        "repo": "https://github.com/tree-sitter/tree-sitter",
    }
    (target / "SOURCE.json").write_text(json.dumps(receipt, indent=2) + "\n")
    print(f"{folder}: {len(files)} files")
