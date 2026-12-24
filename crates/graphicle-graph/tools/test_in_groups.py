#!/usr/bin/env python3
"""`cargo test --all-targets` in groups, for a machine with a small disk.

The engine has about 300 integration test programs, and each holds the whole
engine with its grammars: built together they fill the disk of a hosted macOS
machine. This builds and runs them a group at a time and removes the programs
of a group once they passed. Everything `--all-targets` covers is run: the
list of tests comes from Cargo, and the rest (library, programs, examples,
benchmarks) runs first. It stops at the first failing group.

usage: test_in_groups.py [--size N] [arguments for every cargo call, such as --features x]
"""
import argparse
import json
import pathlib
import subprocess
import sys


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--size", type=int, default=40, help="test programs a group (default: 40)")
    options, cargo = parser.parse_known_args()
    if options.size < 1:
        parser.error("--size must be at least 1")
    metadata = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"],
        check=True, stdout=subprocess.PIPE).stdout)
    chosen = set(metadata.get("workspace_default_members") or metadata["workspace_members"])
    tests = sorted({target["name"] for package in metadata["packages"] if package["id"] in chosen
                    for target in package["targets"] if "test" in target["kind"]})
    if not tests:
        sys.exit("Cargo names no integration test here")
    programs = pathlib.Path(metadata["target_directory"]) / "debug" / "deps"

    def run(*selected: str) -> int:
        return subprocess.run(["cargo", "test", "--locked", *cargo, *selected]).returncode

    if status := run("--lib", "--bins", "--examples", "--benches"):
        return status
    for start in range(0, len(tests), options.size):
        group = tests[start:start + options.size]
        print(f"== integration tests {start + 1} to {start + len(group)} of {len(tests)}", flush=True)
        if status := run(*(part for name in group for part in ("--test", name))):
            return status
        for name in group:
            # `<name>-<hash>`, its .d file and, on macOS, its .dSYM or object files.
            for left in programs.glob(f"{name.replace('-', '_')}-*"):
                if left.is_file():
                    left.unlink()
    return 0


if __name__ == "__main__":
    sys.exit(main())
