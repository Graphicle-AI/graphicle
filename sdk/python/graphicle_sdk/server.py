"""Run a private local Graphicle service for scripts, notebooks and tests.

::

    from graphicle_sdk import LocalServer, Memory

    with LocalServer("/path/to/graphicle", "./graphicle-data", "models.json") as client:
        project = client.project("notes")
        ...

On entry, :class:`LocalServer` runs ``graphicle --data-dir DATA [--config CONFIG] init`` (which
creates a workspace and ``DATA/local-session.json`` the first time and reuses them afterwards),
starts ``graphicle --data-dir DATA [--config CONFIG] serve --port 0``, waits for the line
``Graphicle is ready at http://127.0.0.1:PORT`` on the server's stderr and returns a
:class:`graphicle_sdk.Client` for the saved workspace. The server binds to loopback only and runs the
background job worker, so ``Project.wait``, ``answer`` and ``observe`` complete. On exit the
process is stopped (SIGTERM, then SIGKILL after ``stop_timeout`` seconds).

``binary`` defaults to ``$GRAPHICLE_BIN``, then ``graphicle`` on ``PATH``. ``config`` is the model
configuration file (see ``graphicle config-example``); without one the service has no models, and
imports, retrieval and forgetting still work. The data directory holds the SQLite store and the
workspace capability, a secret: keep it private. The service's recent stderr lines are available
from :meth:`LocalServer.logs`.
"""
from __future__ import annotations

import collections
import collections.abc
import json
import math
import os
import queue
import re
import shutil
import subprocess
import threading
from pathlib import Path
from typing import IO, Any, Deque, Dict, List, Mapping, Optional, Sequence, Tuple, Union

from .client import GraphicleError, Client, _validate_positive_timeout

__all__ = ["LocalServer"]

# The service names its address at the start of a line; a later line can quote anything.
_READY = re.compile(r"Graphicle is ready at (https?://\S+)")
PathLike = Union[str, "os.PathLike[str]"]


def _lookup_env(env: Mapping[str, str], name: str) -> Tuple[bool, Optional[str]]:
    if name in env:
        return True, env[name]
    if os.name == "nt":
        target = name.casefold()
        for key, value in env.items():
            if key.casefold() == target:
                return True, value
    return False, None


def _which(name: str, path: Optional[str]) -> Optional[str]:
    """:func:`shutil.which` without the current folder, where it looks first on Windows: a project
    folder can hold a program of any name."""
    if os.name != "nt" or os.path.dirname(name):
        return shutil.which(name, path=path)
    return _on_path(name, os.environ.get("PATH", "") if path is None else path,
                    os.environ.get("PATHEXT") or ".COM;.EXE;.BAT;.CMD")


def _on_path(name: str, path: str, extensions: str) -> Optional[str]:
    """The first program ``name`` in the absolute folders of ``path``."""
    known = [extension for extension in extensions.split(";") if extension]
    whole = any(name.casefold().endswith(extension.casefold()) for extension in known)
    names = [name] if whole else [name + extension for extension in known]
    for folder in path.split(os.pathsep):
        folder = folder.strip('"')
        if not os.path.isabs(folder):
            continue
        for candidate in names:
            program = os.path.join(folder, candidate)
            if os.path.isfile(program):
                return program
    return None


def _validate_port(value: Any) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 65535:
        raise ValueError("port must be an integer from 0 to 65535")
    return value


def _validate_non_negative_timeout(value: Any, name: str) -> Union[int, float]:
    if (isinstance(value, bool) or not isinstance(value, (int, float))
            or not math.isfinite(value) or value < 0):
        raise ValueError(f"{name} must be finite and non-negative")
    return value


def _normalize_serve_args(value: Any) -> List[str]:
    if (isinstance(value, (str, bytes, bytearray, collections.abc.Mapping))
            or not isinstance(value, collections.abc.Iterable)):
        raise TypeError("serve_args must be a sequence of strings")
    args = list(value)
    if any(not isinstance(item, str) for item in args):
        raise TypeError("serve_args entries must be strings")
    return args


class LocalServer:
    """Context manager that runs ``graphicle serve`` on a free loopback port."""

    def __init__(self, binary: Optional[PathLike], data_dir: PathLike, config: Optional[PathLike] = None,
                 *, name: str = "My workspace", port: int = 0, env: Optional[Mapping[str, str]] = None,
                 startup_timeout: float = 60.0, stop_timeout: float = 10.0, timeout: float = 60.0,
                 serve_args: Sequence[str] = ()) -> None:
        if env is not None:
            has_bin, custom_bin = _lookup_env(env, "GRAPHICLE_BIN")
            has_path, custom_path = _lookup_env(env, "PATH")
            from_env = has_bin or has_path
        else:
            custom_bin = None
            custom_path = None
            from_env = False
        search_path = (custom_path or "") if from_env else None
        env_bin = custom_bin if from_env else os.environ.get("GRAPHICLE_BIN")
        resolved = binary or env_bin or _which("graphicle", search_path)
        if not resolved:
            hint = (
                "pass binary=, set GRAPHICLE_BIN, or include GRAPHICLE_BIN or PATH in env"
                if env is not None
                else "pass binary= or set GRAPHICLE_BIN"
            )
            raise FileNotFoundError(f"graphicle binary not found; {hint}")
        executable = os.path.expanduser(os.fspath(resolved))
        found = _which(executable, search_path)
        if found is None and not os.path.dirname(executable):
            raise FileNotFoundError(f"{executable} is not on PATH; pass the program's path "
                                    f"(for one in this folder, {os.path.join(os.curdir, executable)})")
        self.binary = Path(found or executable).resolve()
        self.data_dir = Path(data_dir).expanduser()
        self.config = Path(config).expanduser() if config is not None else None
        self.name = name
        self.port = _validate_port(port)
        self.env = dict(env) if env is not None else None
        self.startup_timeout = _validate_positive_timeout(startup_timeout, "startup_timeout")
        self.stop_timeout = _validate_non_negative_timeout(stop_timeout, "stop_timeout")
        self.timeout = _validate_positive_timeout(timeout)
        self.serve_args = _normalize_serve_args(serve_args)
        self.process: Optional[subprocess.Popen] = None
        self.url: Optional[str] = None
        self.session: Optional[Dict[str, Any]] = None
        self.client: Optional[Client] = None
        self._log: Deque[str] = collections.deque(maxlen=400)
        self._reader: Optional[threading.Thread] = None

    def __repr__(self) -> str:
        return f"LocalServer(data_dir={str(self.data_dir)!r}, url={self.url!r})"

    def _command(self, *arguments: str) -> list:
        command = [str(self.binary), "--data-dir", str(self.data_dir)]
        if self.config is not None:
            command += ["--config", str(self.config)]
        return command + list(arguments)

    def start(self) -> Client:
        """Initialise the data directory if needed, start the server and return its client.

        If starting the stderr reader fails, the child is stopped before the error reaches the caller.
        """
        if self.process is not None:
            raise RuntimeError("This LocalServer is already running")
        _validate_port(self.port)
        startup_timeout = _validate_positive_timeout(self.startup_timeout, "startup_timeout")
        _validate_non_negative_timeout(self.stop_timeout, "stop_timeout")
        timeout = _validate_positive_timeout(self.timeout)
        init = subprocess.run(self._command("init", "--name", self.name), env=self.env,
                              capture_output=True, text=True, timeout=startup_timeout)
        if init.returncode != 0:
            raise GraphicleError(None, f"graphicle init failed: {(init.stderr or init.stdout).strip()}")
        self.session = json.loads((self.data_dir / "local-session.json").read_text(encoding="utf-8"))
        self._log.clear()
        self.process = subprocess.Popen(
            self._command("serve", "--port", str(self.port), *self.serve_args), env=self.env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", errors="replace")
        try:
            announced: "queue.Queue[Optional[str]]" = queue.Queue()
            # Keep draining stderr for the server's lifetime, so a full pipe never blocks it.
            self._reader = threading.Thread(target=self._drain, args=(self.process.stderr, announced),
                                            name="graphicle-serve-stderr", daemon=True)
            self._reader.start()
            try:
                url = announced.get(timeout=startup_timeout)
            except queue.Empty:
                url = None
            if url is None:
                code = self.stop()
                raise GraphicleError(None, f"graphicle serve did not become ready (exit code {code}): "
                                     f"{self.logs()[-2000:]}")
            self.url = url
            self.client = Client(url, self.session["workspace"], self.session["capability"],
                                 timeout=timeout)
        except BaseException:
            self.stop()
            raise
        return self.client

    def _drain(self, stream: IO[str], announced: "queue.Queue[Optional[str]]") -> None:
        ready = False
        for line in stream:
            self._log.append(line.rstrip("\n"))
            if not ready:
                match = _READY.match(line)
                if match:
                    ready = True
                    announced.put(match.group(1))
        if not ready:
            announced.put(None)

    def stop(self) -> Optional[int]:
        """Stop the server; returns its exit code (``None`` if it was not running)."""
        process, self.process = self.process, None
        self.url = None
        self.client = None
        if process is None:
            return None
        try:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=self.stop_timeout)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
        finally:
            reader, self._reader = self._reader, None
            try:
                # Thread.start can fail after the process was spawned. Joining an unstarted reader would
                # mask that failure and leave the child's stderr open. A finished thread retains its ident.
                if reader is not None and reader.ident is not None:
                    reader.join(timeout=5)
            finally:
                if process.stderr is not None:
                    process.stderr.close()
        return process.returncode

    def logs(self) -> str:
        """The server's most recent stderr lines."""
        return "\n".join(self._log)

    def __enter__(self) -> Client:
        return self.start()

    def __exit__(self, *exc_info: Any) -> bool:
        self.stop()
        return False
