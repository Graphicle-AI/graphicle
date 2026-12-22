import asyncio
import threading
import unittest
import warnings
from unittest.mock import patch

from graphicle_sdk import (
    AsyncClient,
    AsyncMemory,
    AsyncProject,
    AsyncTools,
    Client,
    Memory,
    Project,
    Tools,
)


class AsyncWrapperTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.project = Project(self.client, "project-1", key="memory-api:user_id:alice")

    async def test_async_memory_connector_id_unwraps_async_project(self):
        connectors = [{"id": "conn-1", "name": "memory-api sessions", "kind": "jsonl"}]
        async_client = AsyncClient.wrap(self.client)

        with patch.object(Client, "find_project", return_value=self.project), patch.object(
            Project, "connectors", return_value=connectors
        ):
            async_memory = AsyncMemory(async_client)
            async_project = await async_memory.project_for(user_id="alice")
            self.assertIsInstance(async_project, AsyncProject)

            with warnings.catch_warnings(record=True) as caught:
                warnings.simplefilter("always")
                positional = await async_memory.connector_id(async_project)
                fresh_memory = AsyncMemory(async_client)
                keyword = await fresh_memory.connector_id(project=async_project)

        self.assertEqual(positional, "conn-1")
        self.assertEqual(keyword, "conn-1")
        self.assertEqual(caught, [])

    async def test_async_wrappers_are_idempotent(self):
        async_client = AsyncClient.wrap(self.client)
        rewrapped_client = AsyncClient.wrap(async_client)
        self.assertIs(rewrapped_client.sync, self.client)

        async_project = AsyncProject(self.project)
        rewrapped_project = AsyncProject(async_project)
        self.assertIs(rewrapped_project.sync, self.project)

        memory = Memory(self.client, namespace="notes")
        async_memory = AsyncMemory(memory)
        rewrapped_memory = AsyncMemory(async_memory)
        self.assertIs(rewrapped_memory.sync, memory)
        self.assertIs(rewrapped_memory.sync.client, self.client)
        self.assertEqual(rewrapped_memory.namespace, "notes")

        tools = Tools(self.project, include_write=True)
        async_tools = AsyncTools(tools)
        rewrapped_tools = AsyncTools(async_tools)
        self.assertIs(rewrapped_tools.sync, tools)
        self.assertIs(rewrapped_tools.sync.project, self.project)

        published = [{"name": "read", "annotations": {"readOnlyHint": True}}]
        with patch.object(self.client, "health", return_value={"ok": True}), patch.object(
            self.project, "status", return_value={"ready": True}
        ), patch.object(self.client, "find_project", return_value=self.project), patch.object(
            tools, "_rpc", return_value={"tools": published}
        ):
            self.assertEqual(await rewrapped_client.health(), {"ok": True})
            self.assertEqual(await rewrapped_project.status(), {"ready": True})
            found = await rewrapped_memory.project_for(user_id="alice")
            self.assertIsInstance(found, AsyncProject)
            self.assertEqual(found.id, "project-1")
            self.assertEqual(await rewrapped_tools.names(), ["read"])

    def test_wrapping_existing_memory_or_tools_rejects_options(self):
        memory = Memory(self.client)
        async_memory = AsyncMemory(memory)
        for existing in (memory, async_memory):
            with self.assertRaises(TypeError):
                AsyncMemory(existing, namespace="other")
            with self.assertRaises(TypeError):
                AsyncMemory(existing, max_tokens=512)

        tools = Tools(self.project)
        async_tools = AsyncTools(tools)
        for existing in (tools, async_tools):
            with self.assertRaises(TypeError):
                AsyncTools(existing, include_write=True)
            with self.assertRaises(TypeError):
                AsyncTools(existing, cross_project=True)

    def test_async_wrappers_reject_mismatched_async_wrapper_types(self):
        async_client = AsyncClient.wrap(self.client)
        async_project = AsyncProject(self.project)
        async_memory = AsyncMemory(self.client)
        async_tools = AsyncTools(self.project)

        with self.assertRaises(TypeError):
            AsyncClient.wrap(async_project)
        with self.assertRaises(TypeError):
            AsyncProject(async_client)
        with self.assertRaises(TypeError):
            AsyncMemory(async_project)
        with self.assertRaises(TypeError):
            AsyncMemory(async_tools)
        with self.assertRaises(TypeError):
            AsyncTools(async_client)
        with self.assertRaises(TypeError):
            AsyncTools(async_memory)

    def test_async_memory_and_tools_construct_from_async_wrappers_with_options(self):
        async_client = AsyncClient.wrap(self.client)
        async_memory = AsyncMemory(async_client, namespace="custom", max_tokens=2048)
        self.assertIsInstance(async_memory.sync, Memory)
        self.assertIs(async_memory.sync.client, self.client)
        self.assertEqual(async_memory.namespace, "custom")
        self.assertEqual(async_memory.max_tokens, 2048)
        self.assertIsInstance(async_memory.client, AsyncClient)
        self.assertIs(async_memory.client.sync, self.client)

        async_project = AsyncProject(self.project)
        async_tools = AsyncTools(async_project, include_write=True, cross_project=True)
        self.assertIsInstance(async_tools.sync, Tools)
        self.assertIs(async_tools.sync.project, self.project)
        self.assertTrue(async_tools.include_write)
        self.assertTrue(async_tools.cross_project)
        self.assertIsInstance(async_tools.project, AsyncProject)
        self.assertIs(async_tools.project.sync, self.project)

    async def test_duck_typed_targets_subclasses_and_generator_args(self):
        class StubProject:
            def __init__(self):
                self.id = "stub-1"
                self.seen_generator = False

            def import_documents(self, connector_id, documents):
                self.seen_generator = hasattr(documents, "__next__")
                return {"connector": connector_id, "count": sum(1 for _ in documents)}

        class CustomAsyncClient(AsyncClient):
            __slots__ = ()

        stub = StubProject()
        async_stub = AsyncProject(stub)
        self.assertIs(AsyncProject(async_stub).sync, stub)
        self.assertEqual(async_stub.id, "stub-1")

        docs = ({"id": f"d{i}", "content": "x"} for i in range(2))
        result = await async_stub.import_documents("c1", docs)
        self.assertTrue(stub.seen_generator)
        self.assertEqual(result, {"connector": "c1", "count": 2})

        wrapped = CustomAsyncClient.wrap(AsyncClient.wrap(self.client))
        self.assertIsInstance(wrapped, CustomAsyncClient)
        self.assertIs(wrapped.sync, self.client)


class ConcurrentConnectorTests(unittest.IsolatedAsyncioTestCase):
    async def test_concurrent_first_use_creates_one_connector_across_project_handles(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        first = AsyncProject(Project(client, "project-1"))
        second = AsyncProject(Project(client, "project-1"))
        rows = []
        listed = threading.Event()
        overlapping = threading.Event()

        def command(operation, **arguments):
            if operation == "connector.list":
                snapshot = list(rows)
                # Let a concurrent lookup read the empty list too, if it runs before creation.
                if not listed.is_set():
                    listed.set()
                    overlapping.wait(0.5)
                else:
                    overlapping.set()
                return {"connectors": snapshot}
            self.assertEqual(operation, "connector.add")
            row = {"id": f"conn-{len(rows)}", "kind": "jsonl", "name": arguments["name"]}
            rows.append(row)
            return row

        with patch.object(client, "command", side_effect=command):
            ids = await asyncio.gather(first.connector("notes"), second.connector("notes"))
            self.assertEqual(ids, ["conn-0", "conn-0"])
            self.assertEqual(len(rows), 1)
            self.assertEqual(await first.connector("notes"), "conn-0")
            self.assertEqual(await second.connector("notes"), "conn-0")

    async def test_unrelated_connector_names_and_projects_can_resolve_together(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        first = AsyncProject(Project(client, "project-1"))
        second = AsyncProject(Project(client, "project-2"))
        lookups = threading.Barrier(3, timeout=5)

        def command(operation, **arguments):
            if operation == "connector.list":
                lookups.wait()
                return {"connectors": []}
            self.assertEqual(operation, "connector.add")
            return {"id": arguments["name"]}

        with patch.object(client, "command", side_effect=command):
            ids = await asyncio.gather(
                first.connector("notes"), first.connector("logs"), second.connector("notes")
            )
            self.assertEqual(ids, ["notes", "logs", "notes"])

    async def test_a_failed_creation_does_not_block_another_lookup(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        project = AsyncProject(Project(client, "project-1"))
        empty = {"connectors": []}
        replies = [empty, OSError("connection lost"), empty, {"id": "created"}]
        with patch.object(client, "command", side_effect=replies) as command:
            with self.assertRaises(OSError):
                await project.connector("notes")
            self.assertEqual(await project.connector("notes"), "created")
            self.assertEqual(command.call_count, 4)


if __name__ == "__main__":
    unittest.main()
