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
                with self.assertRaisesRegex(FileNotFoundError, "include GRAPHICLE_BIN or PATH in env"):
                    LocalServer(None, root / "data", env={"PATH": str(empty_custom)})

    def test_empty_custom_graphicle_bin_without_path_stays_isolated(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            host_bin.mkdir()
            host_exe = _make_executable(host_bin, "graphicle")

            with mock.patch.dict(
                os.environ,
                {"PATH": str(host_bin), "GRAPHICLE_BIN": str(host_exe)},
                clear=False,
            ):
                with self.assertRaisesRegex(FileNotFoundError, "include GRAPHICLE_BIN or PATH in env"):
                    LocalServer(None, root / "data", env={"GRAPHICLE_BIN": ""})

    def test_env_without_path_or_graphicle_bin_uses_host_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            custom_home = root / "home"
            host_bin.mkdir()
            custom_home.mkdir()
            host_exe = _make_executable(host_bin, "graphicle")

            with mock.patch.dict(os.environ, {"PATH": str(host_bin), "GRAPHICLE_BIN": ""}, clear=False):
                server = LocalServer(None, root / "data", env={"HOME": str(custom_home)})

            self.assertEqual(server.binary, host_exe.resolve())
            self.assertEqual(server.env, {"HOME": str(custom_home)})

    def test_env_without_path_or_graphicle_bin_uses_host_graphicle_bin(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            host_bin = root / "host-bin"
            custom_home = root / "home"
            host_bin.mkdir()
            custom_home.mkdir()
            host_exe = _make_executable(host_bin, "custom-host-graphicle")

            with mock.patch.dict(os.environ, {"PATH": "", "GRAPHICLE_BIN": str(host_exe)}, clear=False):
                server = LocalServer(None, root / "data", env={"HOME": str(custom_home)})

            self.assertEqual(server.binary, host_exe.resolve())

    def test_explicit_binary_takes_precedence_over_env_lookup(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            explicit_bin = root / "explicit-bin"
            custom_bin = root / "custom-bin"
            explicit_bin.mkdir()
            custom_bin.mkdir()
            explicit_exe = _make_executable(explicit_bin, "explicit-graphicle")
            custom_exe = _make_executable(custom_bin, "graphicle")

            with mock.patch.dict(
                os.environ,
                {"PATH": str(custom_bin), "GRAPHICLE_BIN": str(custom_exe)},
                clear=False,
            ):
                server = LocalServer(
                    explicit_exe,
                    root / "data",
                    env={"GRAPHICLE_BIN": str(custom_exe), "PATH": str(custom_bin)},
                )

            self.assertEqual(server.binary, explicit_exe.resolve())

    def test_env_lookup_case_sensitivity_by_platform(self) -> None:
        from graphicle_sdk.server import _lookup_env

        env = {"Path": r"C:\custom\bin", "graphicle_bin": r"C:\custom\graphicle.exe"}
        with mock.patch.object(os, "name", "nt"):
            self.assertEqual(_lookup_env(env, "PATH"), (True, r"C:\custom\bin"))
            self.assertEqual(_lookup_env(env, "GRAPHICLE_BIN"), (True, r"C:\custom\graphicle.exe"))
            self.assertEqual(_lookup_env({"HOME": r"C:\Users\dev"}, "PATH"), (False, None))
        with mock.patch.object(os, "name", "posix"):
            self.assertEqual(_lookup_env(env, "PATH"), (False, None))
            self.assertEqual(_lookup_env(env, "GRAPHICLE_BIN"), (False, None))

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
