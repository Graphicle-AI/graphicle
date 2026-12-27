import io
import json
import os
import queue
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from graphicle_sdk import LocalServer, server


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


class LocalServerProgramSearchTests(unittest.TestCase):
    """A program is taken from PATH's own folders, never from the current one."""

    def test_a_name_that_path_does_not_hold_is_not_taken_from_the_current_folder(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            empty = root / "empty"
            empty.mkdir()
            _make_executable(root)
            before = os.getcwd()
            os.chdir(root)
            try:
                with mock.patch.dict(os.environ, {"PATH": str(empty), "GRAPHICLE_BIN": ""}, clear=False):
                    with self.assertRaisesRegex(FileNotFoundError, "not on PATH"):
                        LocalServer("graphicle", root / "data")
                    with self.assertRaises(FileNotFoundError):
                        LocalServer(None, root / "data")
            finally:
                os.chdir(before)

    def test_windows_search_reads_absolute_folders_in_order(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            first, second = root / "first", root / "second"
            first.mkdir()
            second.mkdir()
            (root / "graphicle.EXE").write_text("", encoding="utf-8")
            (second / "graphicle.EXE").write_text("", encoding="utf-8")
            before = os.getcwd()
            os.chdir(root)
            try:
                path = os.pathsep.join(["", ".", str(first), str(second)])
                found = server._on_path("graphicle", path, ".COM;.EXE")
                self.assertEqual(found, str(second / "graphicle.EXE"))
                self.assertEqual(server._on_path("graphicle.exe", str(first), ".COM;.EXE"), None)
                self.assertEqual(server._on_path("graphicle.EXE", path, ".COM;.EXE"),
                                 str(second / "graphicle.EXE"))
            finally:
                os.chdir(before)


class _FakeStderr(io.StringIO):
    def __init__(self, text: str = "") -> None:
        super().__init__(text)
        self.closed_calls = 0

    def close(self) -> None:
        self.closed_calls += 1
        super().close()


class _FakeProcess:
    def __init__(self, stderr_text: str = "", *, timeout_on_terminate: bool = False) -> None:
        self.stderr = _FakeStderr(stderr_text)
        self.returncode = None
        self.terminated = False
        self.killed = False
        self.timeout_on_terminate = timeout_on_terminate

    def poll(self):
        return self.returncode

    def terminate(self) -> None:
        self.terminated = True
        if not self.timeout_on_terminate:
            self.returncode = -15

    def kill(self) -> None:
        self.killed = True
        self.returncode = -9

    def wait(self, timeout=None):
        if timeout is not None and self.timeout_on_terminate and not self.killed:
            raise subprocess.TimeoutExpired(cmd=["graphicle", "serve"], timeout=timeout)
        return self.returncode


class LocalServerValidationAndLifecycleTests(unittest.TestCase):
    def _make_server(self, root: Path, **kwargs) -> LocalServer:
        bin_dir = root / "bin"
        bin_dir.mkdir(exist_ok=True)
        exe = _make_executable(bin_dir, "graphicle")
        data_dir = root / "data"
        data_dir.mkdir(exist_ok=True)
        (data_dir / "local-session.json").write_text(
            json.dumps({"workspace": "ws_1", "capability": "cap_secret"}),
            encoding="utf-8",
        )
        return LocalServer(exe, data_dir, **kwargs)

    def test_init_rejects_invalid_port_timeouts_and_serve_args(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            exe = _make_executable(bin_dir, "graphicle")
            data_dir = root / "data"

            for bad_port in (-1, 65536, True, False, 1.5, "8080"):
                with self.subTest(port=bad_port), self.assertRaises(ValueError):
                    LocalServer(exe, data_dir, port=bad_port)  # type: ignore[arg-type]

            for bad_timeout in (0, -1, -0.5, float("nan"), float("inf"), float("-inf"), True, False, "5"):
                with self.subTest(startup_timeout=bad_timeout), self.assertRaises(ValueError):
                    LocalServer(exe, data_dir, startup_timeout=bad_timeout)  # type: ignore[arg-type]
                with self.subTest(timeout=bad_timeout), self.assertRaises(ValueError):
                    LocalServer(exe, data_dir, timeout=bad_timeout)  # type: ignore[arg-type]

            for bad_stop in (-1, -0.1, float("nan"), float("inf"), float("-inf"), True, False, "5"):
                with self.subTest(stop_timeout=bad_stop), self.assertRaises(ValueError):
                    LocalServer(exe, data_dir, stop_timeout=bad_stop)  # type: ignore[arg-type]

            for bad_args in ("--mcp-learning", b"--flag", {"a": "b"}, [123], ["--ok", None]):
                with self.subTest(serve_args=bad_args), self.assertRaises(TypeError):
                    LocalServer(exe, data_dir, serve_args=bad_args)  # type: ignore[arg-type]

            # Boundary valid values succeed.
            srv = LocalServer(exe, data_dir, port=65535, startup_timeout=0.5, stop_timeout=0,
                              timeout=1.5, serve_args=("--mcp-learning",))
            self.assertEqual(srv.port, 65535)
            self.assertEqual(srv.stop_timeout, 0)
            self.assertEqual(srv.serve_args, ["--mcp-learning"])

    def test_start_rejects_mutated_invalid_options_before_spawning(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            server = self._make_server(Path(tmp))
            with mock.patch("graphicle_sdk.server.subprocess.run") as run_mock, \
                 mock.patch("graphicle_sdk.server.subprocess.Popen") as popen_mock:
                for attr, bad_val in (("port", -1), ("startup_timeout", 0), ("stop_timeout", -1), ("timeout", float("nan"))):
                    original = getattr(server, attr)
                    setattr(server, attr, bad_val)
                    try:
                        with self.subTest(attr=attr), self.assertRaises(ValueError):
                            server.start()
                    finally:
                        setattr(server, attr, original)
                run_mock.assert_not_called()
                popen_mock.assert_not_called()

    def test_reader_start_failure_reaps_the_child_and_allows_a_restart(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            server = self._make_server(Path(tmp), stop_timeout=0.01)
            first = _FakeProcess("", timeout_on_terminate=True)
            second = _FakeProcess("Graphicle is ready at http://127.0.0.1:18854\n")
            init = subprocess.CompletedProcess(args=["graphicle", "init"], returncode=0)
            with mock.patch("graphicle_sdk.server.subprocess.run", return_value=init), mock.patch(
                "graphicle_sdk.server.subprocess.Popen", side_effect=[first, second]
            ):
                with (
                    mock.patch("graphicle_sdk.server.threading.Thread.start",
                               side_effect=RuntimeError("can't start new thread")),
                    self.assertRaisesRegex(RuntimeError, "can't start new thread"),
                ):
                    server.start()
                self.assertTrue(first.terminated and first.killed)
                self.assertEqual(first.stderr.closed_calls, 1)
                self.assertIsNone(server._reader)
                self.assertIsNone(server.process)
                self.assertIsNone(server.stop())
                with server as client:
                    self.assertEqual(client.url, "http://127.0.0.1:18854")
                self.assertEqual(second.stderr.closed_calls, 1)

    def test_start_stops_process_and_clears_state_when_wait_is_interrupted(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            server = self._make_server(Path(tmp))
            proc = _FakeProcess("")
            init_ok = subprocess.CompletedProcess(args=["graphicle", "init"], returncode=0, stdout="", stderr="")

            with mock.patch("graphicle_sdk.server.subprocess.run", return_value=init_ok), \
                 mock.patch("graphicle_sdk.server.subprocess.Popen", return_value=proc), \
                 mock.patch.object(queue.Queue, "get", side_effect=KeyboardInterrupt):
                with self.assertRaises(KeyboardInterrupt):
                    server.start()

            self.assertTrue(proc.terminated)
            self.assertEqual(proc.stderr.closed_calls, 1)
            self.assertIsNone(server.process)
            self.assertIsNone(server.url)
            self.assertIsNone(server.client)

    def test_start_stops_process_and_clears_url_when_client_construction_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            server = self._make_server(Path(tmp))
            # Plain http to a non-loopback host causes Client(...) to raise ValueError.
            proc = _FakeProcess("Graphicle is ready at http://example.invalid:8854\n")
            init_ok = subprocess.CompletedProcess(args=["graphicle", "init"], returncode=0, stdout="", stderr="")

            with mock.patch("graphicle_sdk.server.subprocess.run", return_value=init_ok), \
                 mock.patch("graphicle_sdk.server.subprocess.Popen", return_value=proc):
                with self.assertRaises(ValueError):
                    server.start()

            self.assertTrue(proc.terminated)
            self.assertEqual(proc.stderr.closed_calls, 1)
            self.assertIsNone(server.process)
            self.assertIsNone(server.url)
            self.assertIsNone(server.client)

    def test_stop_clears_url_and_client_and_kills_after_stop_timeout(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            server = self._make_server(Path(tmp), stop_timeout=0.05)
            proc = _FakeProcess("Graphicle is ready at http://127.0.0.1:18854\n", timeout_on_terminate=True)
            init_ok = subprocess.CompletedProcess(args=["graphicle", "init"], returncode=0, stdout="", stderr="")

            with mock.patch("graphicle_sdk.server.subprocess.run", return_value=init_ok), \
                 mock.patch("graphicle_sdk.server.subprocess.Popen", return_value=proc):
                client = server.start()

            self.assertEqual(server.url, "http://127.0.0.1:18854")
            self.assertIs(server.client, client)
            code = server.stop()
            self.assertEqual(code, -9)
            self.assertTrue(proc.terminated)
            self.assertTrue(proc.killed)
            self.assertEqual(proc.stderr.closed_calls, 1)
            self.assertIsNone(server.process)
            self.assertIsNone(server.url)
            self.assertIsNone(server.client)
            self.assertIsNone(server.stop())


if __name__ == "__main__":
    unittest.main()
