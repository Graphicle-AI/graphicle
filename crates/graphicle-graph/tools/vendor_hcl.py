#!/usr/bin/env python3
"""Pin the generated native HCL grammar, independently of its Rust release."""
import hashlib
import io
import json
import tarfile
import urllib.request
from pathlib import Path

from vendor_patched_grammars import harden

ROOT = Path(__file__).resolve().parents[1]
URL = "https://files.pythonhosted.org/packages/06/c9/ed79f643b0cec3e123171c09caffb6088a6111025a20fc69112b1468828b/tree_sitter_hcl-1.2.0.tar.gz"
SHA = "f86cb7a9fd5cb93d83e2f788ae155544464c47755d09190505de562c0d6ad1dd"
data = urllib.request.urlopen(URL, timeout=60).read()
assert hashlib.sha256(data).hexdigest() == SHA
archive = tarfile.open(fileobj=io.BytesIO(data))
files = {}
for name in ["LICENSE", "src/parser.c", "src/scanner.c", "src/tree_sitter/parser.h", "src/tree_sitter/alloc.h", "src/tree_sitter/array.h"]:
    entry = archive.getmember("tree_sitter_hcl-1.2.0/" + name)
    assert entry.isfile()
    blob = archive.extractfile(entry).read()
    relative = name.replace("src/", "grammar/", 1)
    destination = ROOT / "vendor/tree-sitter-hcl" / relative
    destination.parent.mkdir(parents=True, exist_ok=True)
    destination.write_bytes(blob)
    files[relative] = hashlib.sha256(blob).hexdigest()
NOTE = "Native dependency, not Graphify application code. Exact generated parser differs from crates.io 1.1.0. Every file is the sdist's except grammar/scanner.c, which carries the patch: a failed allocation or a malformed saved state no longer ends the process, a heredoc identifier ends at 4,096 bytes and the template stack at 4,096 levels."
receipt = {"url": URL, "sha256": SHA, "files": files, **harden(ROOT / "vendor/tree-sitter-hcl", "grammar/scanner.c", files, NOTE)}
(ROOT / "vendor/tree-sitter-hcl/SOURCE.json").write_text(json.dumps(receipt, indent=2) + "\n")
print(json.dumps(receipt, indent=2))
