"""Asynchronous use of the SDK. Each public instance call runs the blocking method
in a worker thread (``asyncio.to_thread``), so the SDK stays standard-library only.

::

    import asyncio
    from graphicle_sdk import AsyncClient

    async def main():
        client = AsyncClient.from_session("http://127.0.0.1:8854")
        project = await client.project("notes")
        chats = await project.connector("chats")
        await project.import_documents(chats, [{"id": "s1", "content": "user: We ship on Friday."}])
        packet = await project.context("When do we ship?")
        receipt = await project.forget(chats, ["s1"])

    asyncio.run(main())

Every public instance method of :class:`~graphicle_sdk.Client`, :class:`~graphicle_sdk.Project`,
:class:`~graphicle_sdk.Memory` and :class:`~graphicle_sdk.Tools` has an awaitable counterpart with
the same arguments and result. Constructors and class factories stay synchronous;
in particular, ``AsyncClient.from_session(...)`` returns the client directly.
Results that are SDK objects come back wrapped, so
``await client.project(...)`` is an :class:`AsyncProject`; other attributes (``id``, ``url``,
``namespace`` ...) are read directly, and ``.sync`` is the wrapped object. Calls may run
concurrently; the service serializes writes, and a :class:`~graphicle_sdk.Memory` serializes the
session-connector lookup/create used by first writes while keeping cached write lookups lock-free.
"""
from __future__ import annotations

import asyncio
import functools
import os
from typing import Any, Union

from .client import Client, Project
from .memory import Memory
from .tools import Tools

__all__ = ["AsyncClient", "AsyncMemory", "AsyncProject", "AsyncTools"]


class _Async:
    __slots__ = ("_target",)

    def __init__(self, target: Any) -> None:
        self._target = target

    @property
    def sync(self) -> Any:
        """The wrapped blocking object."""
        return self._target

    def __getattr__(self, name: str) -> Any:
        if name == "_target":  # not yet assigned (copying, unpickling): never recurse
            raise AttributeError(name)
        value = getattr(self._target, name)
        if name.startswith("_"):
            return value
        if callable(value) and not isinstance(value, type):
            @functools.wraps(value)
            async def call(*args: Any, **kwargs: Any) -> Any:
                unwrapped_args = tuple(_unwrap(arg) for arg in args)
                unwrapped_kwargs = {key: _unwrap(item) for key, item in kwargs.items()}
                return _wrap(await asyncio.to_thread(value, *unwrapped_args, **unwrapped_kwargs))
            return call
        return _wrap(value)

    def __repr__(self) -> str:
        return f"{type(self).__name__}({self._target!r})"


def _unwrap(value: Any) -> Any:
    while isinstance(value, _Async):
        value = value._target
    return value


def _wrap(value: Any) -> Any:
    if isinstance(value, Client):
        return AsyncClient.wrap(value)
    if isinstance(value, Project):
        return AsyncProject(value)
    if isinstance(value, Memory):
        return AsyncMemory(value)
    if isinstance(value, Tools):
        return AsyncTools(value)
    return value


class AsyncClient(_Async):
    """:class:`~graphicle_sdk.Client` with awaitable methods; the arguments are the same."""

    __slots__ = ()

    def __init__(self, url: str, workspace: str, capability: str, timeout: float = 60, *,
                 insecure_http: bool = False) -> None:
        super().__init__(Client(url, workspace, capability, timeout, insecure_http=insecure_http))

    @classmethod
    def wrap(cls, client: Union[Client, "AsyncClient"]) -> "AsyncClient":
        """Awaitable methods over an existing :class:`~graphicle_sdk.Client`."""
        if isinstance(client, _Async) and not isinstance(client, AsyncClient):
            raise TypeError(f"Expected a Client or AsyncClient, got {type(client).__name__}")
        wrapped = cls.__new__(cls)
        _Async.__init__(wrapped, _unwrap(client))
        return wrapped

    @classmethod
    def from_session(cls, url: str, data_dir: Union[str, "os.PathLike[str]", None] = None,
                     timeout: float = 60, *, insecure_http: bool = False) -> "AsyncClient":
        """Connect with the owner session ``graphicle init`` saved in ``data_dir``."""
        return cls.wrap(Client.from_session(url, data_dir, timeout, insecure_http=insecure_http))


class AsyncProject(_Async):
    """:class:`~graphicle_sdk.Project` with awaitable methods."""

    __slots__ = ()

    def __init__(self, project: Union[Project, "AsyncProject"]) -> None:
        if isinstance(project, _Async) and not isinstance(project, AsyncProject):
            raise TypeError(f"Expected a Project or AsyncProject, got {type(project).__name__}")
        super().__init__(_unwrap(project))


class AsyncMemory(_Async):
    """:class:`~graphicle_sdk.Memory` with awaitable methods: ``AsyncMemory(client, **options)``
    takes a (sync or async) client and the options of ``Memory``, or wraps a (sync or async)
    ``Memory``."""

    __slots__ = ()

    def __init__(self, memory: Any, **options: Any) -> None:
        if isinstance(memory, _Async) and not isinstance(memory, (AsyncClient, AsyncMemory)):
            raise TypeError(
                f"Expected a Client, AsyncClient, Memory or AsyncMemory, got {type(memory).__name__}"
            )
        unwrapped = _unwrap(memory)
        if isinstance(unwrapped, Memory):
            if options:
                raise TypeError("options cannot be passed when wrapping an existing Memory")
            target = unwrapped
        else:
            target = Memory(unwrapped, **options)
        super().__init__(target)


class AsyncTools(_Async):
    """:class:`~graphicle_sdk.Tools` with awaitable methods: ``AsyncTools(project, include_write=...,
    cross_project=...)`` takes a (sync or async) project, or wraps a (sync or async) ``Tools``."""

    __slots__ = ()

    def __init__(self, tools: Any, **options: Any) -> None:
        if isinstance(tools, _Async) and not isinstance(tools, (AsyncProject, AsyncTools)):
            raise TypeError(
                f"Expected a Project, AsyncProject, Tools or AsyncTools, got {type(tools).__name__}"
            )
        unwrapped = _unwrap(tools)
        if isinstance(unwrapped, Tools):
            if options:
                raise TypeError("options cannot be passed when wrapping an existing Tools")
            target = unwrapped
        else:
            target = Tools(unwrapped, **options)
        super().__init__(target)
