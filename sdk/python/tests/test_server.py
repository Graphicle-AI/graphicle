import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from graphicle_sdk import LocalServer


def _make_executable(folder: Path, name: str = "graphicle") -> Path:
    filename = f"{name}.cmd" if sys.platform == "win32" else name
    path = folder / filename
    content = "@exit /b 0\r\n" if sys.platform == "win32" else "#!/bin/sh\nexit 0\n"
    path.write_text(content, encoding="utf-8")
    if sys.platform != "win32":
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class LocalServerBinaryResolutionTests(unittest.TestCase):
    def test_uses_custom_env_path_when_binary_is_none(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            custom_bin = root / "custom-bin"
            host_bin.mkdir()
            custom_bin.mkdir()
            _make_executable(host_bin, "graphicle")
            custom_exe = _make_executable(custom_bin, "graphicle")

            with mock.patch.dict(os.environ, {"PATH": str(host_bin), "GRAPHICLE_BIN": ""}, clear=False):
                server = LocalServer(None, root / "data", env={"PATH": str(custom_bin)})

            self.assertEqual(server.binary, custom_exe.resolve())

    def test_uses_custom_env_path_when_host_path_lacks_binary(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            empty_host = root / "empty-host"
            custom_bin = root / "custom-bin"
            empty_host.mkdir()
            custom_bin.mkdir()
            custom_exe = _make_executable(custom_bin, "graphicle")

            with mock.patch.dict(os.environ, {"PATH": str(empty_host), "GRAPHICLE_BIN": ""}, clear=False):
                server = LocalServer(None, root / "data", env={"PATH": str(custom_bin)})

            self.assertEqual(server.binary, custom_exe.resolve())

    def test_uses_custom_env_graphicle_bin_over_host_env(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            custom_bin = root / "custom-bin"
            host_bin.mkdir()
            custom_bin.mkdir()
            host_exe = _make_executable(host_bin, "graphicle")
            custom_exe = _make_executable(custom_bin, "custom-graphicle")

            with mock.patch.dict(os.environ, {"GRAPHICLE_BIN": str(host_exe)}, clear=False):
                server = LocalServer(None, root / "data", env={"GRAPHICLE_BIN": str(custom_exe)})

            self.assertEqual(server.binary, custom_exe.resolve())

    def test_empty_custom_graphicle_bin_falls_back_to_custom_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            custom_bin = root / "custom-bin"
            custom_bin.mkdir()
            custom_exe = _make_executable(custom_bin, "graphicle")

            with mock.patch.dict(os.environ, {"PATH": "", "GRAPHICLE_BIN": ""}, clear=False):
                server = LocalServer(
                    None,
                    root / "data",
                    env={"GRAPHICLE_BIN": "", "PATH": str(custom_bin)},
                )

            self.assertEqual(server.binary, custom_exe.resolve())

    def test_isolated_env_does_not_leak_host_graphicle_bin_or_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            empty_custom = root / "empty-custom"
            host_bin.mkdir()
            empty_custom.mkdir()
            host_exe = _make_executable(host_bin, "graphicle")

            with mock.patch.dict(
                os.environ,
                {"PATH": str(host_bin), "GRAPHICLE_BIN": str(host_exe)},
                clear=False,
            ):
                with self.assertRaises(FileNotFoundError):
                    LocalServer(None, root / "data", env={"PATH": str(empty_custom)})

    def test_none_env_falls_back_to_process_environ(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            host_bin.mkdir()
            host_exe = _make_executable(host_bin, "graphicle")

            with mock.patch.dict(os.environ, {"GRAPHICLE_BIN": str(host_exe)}, clear=False):
                server = LocalServer(None, root / "data")

            self.assertEqual(server.binary, host_exe.resolve())


if __name__ == "__main__":
    unittest.main()
