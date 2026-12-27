"""Timestamp parsing is consistent across supported Python versions."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, Memory
from graphicle_sdk.client import Project
from graphicle_sdk.memory import _session_time


class SessionTimeTests(unittest.TestCase):
    def test_fractional_seconds_are_normalized_without_changing_text(self):
        cases = (
            ("2025-01-02T03:04:05.1Z", "2025-01-02T03:04:05.100000Z"),
            ("2025-01-02T03:04:05.12Z", "2025-01-02T03:04:05.120000Z"),
            ("2025-01-02T03:04:05.100Z", "2025-01-02T03:04:05.100000Z"),
            ("2025-01-02T03:04:05.1234567Z", "2025-01-02T03:04:05.123456Z"),
            ("2025-01-02T03:04:05,5Z", "2025-01-02T03:04:05.500000Z"),
            ("2025-01-02T03:04:05.12+05:30", "2025-01-02T03:04:05.120000+05:30"),
            ("2025-01-02T03:04:05Z", "2025-01-02T03:04:05Z"),
        )

        for text, expected in cases:
            with self.subTest(text=text):
                self.assertEqual(_session_time(text), (text, expected))


class MemoryAddTimestampTests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.memory = Memory(self.client)
        self.project = Project(self.client, "project-1", key="memory-api:user_id:alice")

    def test_fractional_spellings_record_the_same_source_timestamp(self):
        imported_documents = []

        def fake_import(connector_id, documents):
            self.assertEqual(connector_id, "conn-1")
            imported_documents.extend(documents)
            return {"imported": 1, "forgotten_skipped": 0}

        with patch.object(self.client, "project", return_value=self.project), patch.object(
            Project,
            "connectors",
            return_value=[{"id": "conn-1", "name": "memory-api sessions", "kind": "jsonl"}],
        ), patch.object(self.memory, "_optional_read", return_value=None), patch.object(
            Project, "import_documents", side_effect=fake_import
        ):
            for timestamp in ("2025-01-02T03:04:05.1Z", "2025-01-02T03:04:05.100Z"):
                self.memory.add("Hello.", user_id="alice", timestamp=timestamp)

        self.assertEqual(len(imported_documents), 2)
        self.assertEqual(
            [document.get("source_timestamp") for document in imported_documents],
            ["2025-01-02T03:04:05.100000Z"] * 2,
        )
        self.assertIn("Conversation date: 2025-01-02T03:04:05.1Z", imported_documents[0]["content"])
        self.assertIn(
            "Conversation date: 2025-01-02T03:04:05.100Z", imported_documents[1]["content"]
        )


if __name__ == "__main__":
    unittest.main()
