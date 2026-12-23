"""A session that two session connectors hold: every copy is found, updated and forgotten."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Memory
from graphicle_sdk.client import Project
from graphicle_sdk.memory import SCHEMA

DIGEST = "0123456789abcdef0123456789abcdef"


class MemoryCopiesTests(unittest.TestCase):
    def setUp(self):
        self.memory = Memory(Client("http://127.0.0.1:8854", "workspace-1", "capability"))
        self.connectors = [{"id": name, "name": self.memory.connector_name, "kind": "jsonl"}
                           for name in ("conn-1", "conn-2")]

    def test_every_copy_is_found_when_another_thread_drops_the_connector_cache(self):
        def read(_project, source_id, **_options):
            self.memory._connectors.clear()  # as a concurrent call on this object may do
            return {"id": source_id}

        with patch.object(Project, "connectors", return_value=self.connectors), \
                patch.object(self.memory, "_optional_read", side_effect=read), \
                patch.object(Project, "forget", side_effect=lambda connector, ids: connector) as forget:
            deleted = self.memory.delete(f"proj-1.{DIGEST}")

        self.assertEqual(deleted["receipts"], ["conn-1", "conn-2"])
        self.assertEqual(forget.call_count, 2)

    def _delete_all(self, still_stored):
        ids = [f"connector:{connector}:proj-1.{DIGEST}" for connector in ("conn-1", "conn-2")]
        forgotten = []
        gone = set()

        def forget(connector, documents):
            if connector == "conn-1":  # another caller forgot this batch first
                if not still_stored:
                    gone.add(ids[0])
                raise GraphicleError(400, "None of these documents exist in this connector")
            forgotten.append((connector, documents))
            return {"id": "receipt"}

        def read(_project, source_id, **_options):
            if source_id in gone:
                return None
            return {"metadata": {"schema": SCHEMA, "user_id": "ana"}}

        project = Project(self.memory.client, "proj-1")
        with patch.object(self.memory, "_project", return_value=project), \
                patch.object(self.memory, "_sessions", return_value=ids), \
                patch.object(self.memory, "_optional_read", side_effect=read), \
                patch.object(Project, "forget", side_effect=forget):
            return self.memory.delete_all(user_id="ana"), forgotten

    def test_delete_all_goes_on_when_another_caller_forgot_a_batch_first(self):
        result, forgotten = self._delete_all(still_stored=False)
        self.assertEqual(forgotten, [("conn-2", [f"proj-1.{DIGEST}"])])
        self.assertEqual((result["deleted"], len(result["receipts"])), (1, 1))

    def test_delete_all_raises_when_a_refused_batch_is_still_stored(self):
        with self.assertRaises(GraphicleError):
            self._delete_all(still_stored=True)


if __name__ == "__main__":
    unittest.main()
