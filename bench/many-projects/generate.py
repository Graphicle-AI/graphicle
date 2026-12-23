#!/usr/bin/env python3
"""Write a workspace of many Python projects that import from each other.

Every project is one package with the same number of modules. `lib00` is
imported by the ten projects after it and the last project by none; every
project also imports from one or two others and from packages no project
exports. Each has Markdown pages that name
its own functions and, unless told otherwise, some of `lib00`'s. The files are the same on every run.
"""
from __future__ import annotations

import argparse
from pathlib import Path

CLASSES, METHODS, FUNCTIONS = 10, 4, 21
# One node for the module, its classes, their methods and its functions.
NODES_PER_MODULE = 1 + CLASSES + CLASSES * METHODS + FUNCTIONS


def name(project: int) -> str:
    return f"lib{project:02d}"


def imported(project: int, projects: int) -> list[int]:
    """The projects `project` imports from."""
    found = {(project * 7 + 3) % projects, (project * 11 + 5) % projects}
    found -= {0, projects - 1}
    if 1 <= project <= 10:
        found.add(0)
    found.discard(project)
    return sorted(found)


def module(project: int, at: int, modules: int, projects: int) -> str:
    own = name(project)
    lines = ["import os", "import numpy", f"import vendor_{at % 7}"]
    for other in imported(project, projects):
        target = (at * 3 + project) % modules
        lines.append(f"from {name(other)}.m{target:03d} import f{at % FUNCTIONS}, C{at % CLASSES}")
    if at:
        lines.append(f"from {own}.m{at - 1:03d} import f0 as before")
    lines.append("")
    for c in range(CLASSES):
        lines += ["", f"class C{c}:"]
        for m in range(METHODS):
            lines += [f"    def m{c}_{m}(self, value):", f"        return f{(c + m) % FUNCTIONS}(value) + {at}", ""]
    for f in range(FUNCTIONS):
        call = f"f{f + 1}(value)" if f + 1 < FUNCTIONS else "numpy.sum(value)"
        lines += ["", f"def f{f}(value):", f"    return {call} if value else {at * 100 + f}", ""]
    return "\n".join(lines) + "\n"


def page(project: int, at: int, modules: int, across: bool) -> str:
    own = name(project)
    lines = [f"# {own}, page {at}", ""]
    for n in range(20):
        lines.append(f"Call `{own}.m{(at * 5 + n) % modules:03d}.f{n}` or `C{n % CLASSES}` for step {n}.")
    for n in range(5 if across else 0):
        lines.append(f"It wraps `lib00.m{(at + n) % modules:03d}.f{n}`.")
    return "\n".join(lines) + "\n"


def write(root: Path, projects: int, nodes: int, across: bool = True) -> int:
    modules = max(2, round(nodes / projects / NODES_PER_MODULE))
    for project in range(projects):
        own = name(project)
        package = root / own / own
        package.mkdir(parents=True, exist_ok=True)
        needs = ["numpy"] + [f"vendor_{n}" for n in range(7)] + [name(other) for other in imported(project, projects)]
        (root / own / "pyproject.toml").write_text(
            f'[project]\nname = "{own}"\nversion = "1.0.0"\ndependencies = [' + ", ".join(f'"{need}"' for need in needs) + "]\n"
        )
        (package / "__init__.py").write_text("")
        for at in range(modules):
            (package / f"m{at:03d}.py").write_text(module(project, at, modules, projects))
        docs = root / own / "docs"
        docs.mkdir(exist_ok=True)
        for at in range(10):
            (docs / f"page{at}.md").write_text(page(project, at, modules, across))
    return modules


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--projects", type=int, default=45)
    parser.add_argument("--nodes", type=int, default=730_000)
    parser.add_argument("--own-names-only", action="store_true", help="pages name no other project's functions")
    args = parser.parse_args()
    print(write(args.root, args.projects, args.nodes, not args.own_names_only), "modules per project")
