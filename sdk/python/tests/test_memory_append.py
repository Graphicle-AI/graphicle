"""Writes to a stored session when another writer comes between the read and the write."""
import hashlib
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Memory, Project, render_messages
from graphicle_sdk.memory import SCHEMA, _digest

ELSEWHERE = "user: from elsewhere\n\n"


class MemoryAppendTests(unittest.TestCase):
    """One store of two connectors, with the service's rule for ``expected_sha256``."""

    def setUp(self):
        self.memory = Memory(Client("http://127.0.0.1:8854", "workspace-1", "capability"))
        self.project = Project(self.memory.client, "proj-1")
        self.memory_id = "proj-1." + _digest({"user_id": "ana"}, render_messages("one"))
        self.docs = {}
        self.interruptions = 0
        self.keep("conn-1", {"id": self.memory_id, "title": "Conversation", "content": render_messages("one"),
                             "metadata": {"schema": SCHEMA, "user_id": "ana", "created_at": "2026-12-09T00:00:00Z"}})
        for name, fake in [("read_document", self.read_document), ("import_documents", self.store),
                           ("read", self.read), ("sources", lambda _project: [{"id": key} for key in self.docs]),
                           ("connectors", lambda _project: [
                               {"id": connector, "name": self.memory.connector_name, "kind": "jsonl"}
                               for connector in ("conn-1", "conn-2")])]:
            patcher = patch.object(Project, name, fake)
            patcher.start()
            self.addCleanup(patcher.stop)
        for name in ("find_project", "project"):
            patcher = patch.object(self.memory.client, name, return_value=self.project)
            patcher.start()
            self.addCleanup(patcher.stop)

    def keep(self, connector, document):
        document = {key: value for key, value in document.items() if key != "expected_sha256"}
        document["sha256"] = hashlib.sha256(document["content"].encode()).hexdigest()
        document["total_bytes"] = len(document["content"].encode())
        self.docs[f"connector:{connector}:{document['id']}"] = document

    def read_document(self, source_id):
        return dict(self.docs[source_id])

    def read(self, source_id, **_options):
        if source_id not in self.docs:
            raise GraphicleError(400, "Source unavailable")
        return dict(self.docs[source_id])

    def store(self, connector, documents):
        [document] = documents
        source_id = f"connector:{connector}:{document['id']}"
        if self.interruptions and source_id in self.docs:
            self.interruptions -= 1
            stored = self.docs[source_id]
            self.keep(connector, dict(stored, content=stored["content"] + ELSEWHERE))
        if "expected_sha256" in document and (source_id not in self.docs or
                                              self.docs[source_id]["sha256"] != document["expected_sha256"]):
            raise GraphicleError(409, "Source changed; read it again")
        self.keep(connector, document)
        return {"imported": 1, "forgotten_skipped": 0}

    def texts(self):
        return [document["content"] for document in self.docs.values()]

    def test_an_append_keeps_a_write_that_came_between(self):
        self.interruptions = 2
        [grown] = self.memory.append(self.memory_id, "two")["results"]
        self.assertEqual(self.texts(), ["user: one\n\n" + ELSEWHERE * 2 + "user: two\n\n"])
        self.assertEqual(grown["memory"], self.texts()[0])

    def test_metadata_written_at_the_same_time_does_not_drop_turns(self):
        self.interruptions = 1
        self.memory.update(self.memory_id, metadata={"topic": "x"})
        self.assertEqual(self.texts(), ["user: one\n\n" + ELSEWHERE])
        self.interruptions = 1
        [again] = self.memory.add("one", user_id="ana", metadata={"topic": "y"})["results"]
        self.assertEqual((again["event"], self.texts()), ("UPDATE", ["user: one\n\n" + ELSEWHERE * 2]))

    def test_an_extension_that_diverged_becomes_its_own_session(self):
        self.interruptions = 1
        [added] = self.memory.add([{"role": "user", "content": "one"}, {"role": "user", "content": "two"}],
                                  user_id="ana", extend=True)["results"]
        self.assertEqual(added["event"], "ADD")
        self.assertEqual(self.texts(), ["user: one\n\n" + ELSEWHERE, "user: one\n\nuser: two\n\n"])

    def test_an_edited_session_is_not_taken_for_a_grown_one(self):
        self.memory.update(self.memory_id, text="user: one\n\nand a summary")
        self.assertEqual(self.memory.add("one", user_id="ana")["results"][0]["event"], "UPDATE")
        self.assertEqual(self.texts(), ["user: one\n\n"])

    def test_every_copy_gets_the_same_text_once(self):
        self.keep("conn-2", self.docs[f"connector:conn-1:{self.memory_id}"])
        self.memory.append(self.memory_id, "two")
        self.assertEqual(self.texts(), ["user: one\n\nuser: two\n\n"] * 2)

    def test_an_endless_conflict_is_raised(self):
        self.interruptions = 10 ** 6
        with self.assertRaises(GraphicleError):
            self.memory.append(self.memory_id, "two")


if __name__ == "__main__":
    unittest.main()
