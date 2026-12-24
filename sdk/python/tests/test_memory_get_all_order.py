"""Memory.get_all orders sessions by memory id across session connectors."""
import unittest
from unittest.mock import patch

from graphicle_sdk import AsyncMemory, Client, Memory
from graphicle_sdk.client import Project
from graphicle_sdk.memory import SCHEMA

SMALL_ID = "project-1.00000000000000000000000000000000"
LARGE_ID = "project-1.ffffffffffffffffffffffffffffffff"


class MemoryGetAllOrderMixin:
    def setUp(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.memory = Memory(client)
        self.project = Project(client, "project-1", key="memory-api:user_id:alice")
        self.source_ids = [
            f"connector:conn-1:{LARGE_ID}",
            f"connector:conn-2:{SMALL_ID}",
        ]
        self.documents = {
            source_id: {
                "id": source_id,
                "content": memory_id,
                "metadata": {"schema": SCHEMA, "user_id": "alice"},
            }
            for source_id, memory_id in zip(self.source_ids, (LARGE_ID, SMALL_ID))
        }

    def patches(self):
        return (
            patch.object(Client, "find_project", return_value=self.project),
            patch.object(Project, "sources", return_value=[{"id": item} for item in self.source_ids]),
            patch.object(Project, "read_document", side_effect=self.documents.__getitem__),
        )


class MemoryGetAllOrderTests(MemoryGetAllOrderMixin, unittest.TestCase):
    def test_top_k_uses_memory_id_order_across_connectors(self):
        find_project, sources, read_document = self.patches()
        with find_project, sources, read_document:
            first = self.memory.get_all(user_id="alice", top_k=1)["results"]
            both = self.memory.get_all(user_id="alice", top_k=2)["results"]

        self.assertEqual([item["id"] for item in first], [SMALL_ID])
        self.assertEqual([item["id"] for item in both], [SMALL_ID, LARGE_ID])


class AsyncMemoryGetAllOrderTests(MemoryGetAllOrderMixin, unittest.IsolatedAsyncioTestCase):
    async def test_async_wrapper_uses_memory_id_order(self):
        find_project, sources, read_document = self.patches()
        with find_project, sources, read_document:
            result = await AsyncMemory(self.memory).get_all(user_id="alice", top_k=1)

        self.assertEqual([item["id"] for item in result["results"]], [SMALL_ID])


if __name__ == "__main__":
    unittest.main()
