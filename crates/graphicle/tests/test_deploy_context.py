"""The server image (deploy/Dockerfile) gets every file its crates need to
build. No Docker: the COPY lines and the ignore file are read as text."""
import os
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
CRATES = ('crates/graphicle-graph', 'crates/graphicle-memory', 'crates/graphicle')


def copied():
    """Sources of the build stage's COPY lines."""
    stage = (ROOT / 'deploy/Dockerfile').read_text().split('\nFROM ')[1]
    return {name for line in re.findall(r'^COPY (?!--from)(.*)$', stage, re.M) for name in line.split()[:-1]}


def sent():
    lines = (ROOT / 'deploy/Dockerfile.dockerignore').read_text().splitlines()
    return {line[1:].rstrip('/') for line in lines if line.startswith('!')}


def test_every_build_script_is_copied_and_sent():
    scripts = [f'{crate}/build.rs' for crate in CRATES if (ROOT / crate / 'build.rs').is_file()]
    assert len(scripts) == 3
    for script in scripts:
        assert script in copied(), script
        assert script in sent(), script


def test_every_file_compiled_in_is_copied():
    """`include_str!` and `include_bytes!` of files outside a crate's src."""
    found = set()
    for crate in CRATES:
        for source in (ROOT / crate / 'src').rglob('*.rs'):
            text = source.read_text(encoding='utf-8')
            for name in re.findall(r'include_(?:str|bytes)!\(\s*"([^"]+)"', text):
                path = Path(os.path.normpath(source.parent / name)).relative_to(ROOT).as_posix()
                # Only test modules include a crate's tests folder.
                if not path.startswith(f'{crate}/tests/'):
                    found.add(path)
    assert 'crates/graphicle-graph/Cargo.lock' in found
    for path in sorted(found):
        parents = {path, *(parent.as_posix() for parent in Path(path).parents)}
        assert parents & copied(), path


def test_every_copied_file_exists_and_is_sent():
    for name in copied():
        assert name in sent(), name
        # Written by tools/prepare_linux_context.py before the image is built.
        if not name.endswith(('.vendor', '.offline')):
            assert (ROOT / name).exists(), name
