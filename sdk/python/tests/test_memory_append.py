"""Appending to a stored session when another writer comes between the read and the write."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Memory, Project, render_messages
from graphicle_sdk.memory import SCHEMA

MEMORY_ID = "proj-1." + "a" * 32


class MemoryAppendTests(unittest.TestCase):
    def setUp(self):
        self.memory = Memory(Client("http://127.0.0.1:8854", "workspace-1", "capability"))
        self.project = Project(self.memory.client, "proj-1")
        self.text = render_messages("one")
        self.version = 1
        self.interruptions = 0

    def append(self, copies=("conn-1",)):
        written = []

        def read(_source_id):
            return {"title": "Conversation", "content": self.text, "sha256": f"v{self.version}",
                    "metadata": {"schema": SCHEMA, "user_id": "ana"}}

        def store(connector, documents):
            [document] = documents
            if self.interruptions and "expected_sha256" in document:
                self.interruptions -= 1
                self.version += 1
                self.text += "user: from elsewhere\n\n"
                raise GraphicleError(409, "Source changed; read it again")
            written.append((connector, document))
            return {"imported": 1, "forgotten_skipped": 0}

        sources = [f"connector:{name}:{MEMORY_ID}" for name in copies]
        with patch.object(self.memory, "_copies", return_value=(self.project, sources)), \
                patch.object(self.project, "read_document", side_effect=read), \
                patch.object(self.project, "import_documents", side_effect=store):
            return self.memory.append(MEMORY_ID, "two"), written

    def test_a_write_that_came_between_is_kept(self):
        self.interruptions = 2
        result, [(_, document)] = self.append()
        elsewhere = "user: from elsewhere\n\n"
        self.assertEqual(document["content"], "user: one\n\n" + elsewhere * 2 + "user: two\n\n")
        self.assertEqual(document["expected_sha256"], "v3")
        self.assertEqual(result["results"][0]["memory"], document["content"])

    def test_every_copy_gets_the_same_text_once(self):
        _, written = self.append(copies=("conn-1", "conn-2"))
        self.assertEqual([name for name, _ in written], ["conn-1", "conn-2"])
        self.assertEqual({document["content"] for _, document in written}, {"user: one\n\nuser: two\n\n"})

    def test_an_endless_conflict_is_raised(self):
        self.interruptions = 10 ** 6
        with self.assertRaises(GraphicleError):
            self.append()


if __name__ == "__main__":
    unittest.main()
