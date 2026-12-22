"""A malformed late document must not leave the first delta batch committed."""
import math
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, Project


class ImportPreflightTests(unittest.TestCase):
    def setUp(self):
        self.project = Project(Client("http://localhost:8854", "ws", "test"), "project")

    def test_bad_id_in_a_later_batch_stops_the_whole_import(self):
        for bad in (None, False, 123, [], "", "  ", "x" * 501, "é" * 251):
            docs = ({"id": key, "content": "body"} for key in ("first", "second", bad))
            with self.subTest(bad=bad), patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 2), patch.object(
                self.project, "command", return_value={"imported": 2}
            ) as send:
                with self.assertRaisesRegex(ValueError, "document id"):
                    self.project.import_documents("notes", docs, deleted_ids=["old"])
                send.assert_not_called()

    def test_non_finite_metadata_in_a_later_batch_is_detected_before_writing(self):
        for value in (math.nan, math.inf, -math.inf):
            docs = [{"id": "a", "content": "first"},
                    {"id": "b", "content": "last", "metadata": {"scores": [value]}}]
            with self.subTest(value=value), patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 1), patch.object(
                self.project, "command", return_value={"imported": 1}
            ) as send:
                with self.assertRaises(ValueError):
                    self.project.import_documents("notes", docs)
                send.assert_not_called()

    def test_preserves_valid_ids_exactly_at_the_byte_limit(self):
        keys = ["é" * 250, " keep spaces "]
        docs = [{"id": key, "content": "body"} for key in keys]
        with patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 1), patch.object(
            self.project, "command", return_value={"imported": 1}
        ) as send:
            self.project.import_documents("notes", docs)
        self.assertEqual([call.kwargs["documents"][0]["id"] for call in send.call_args_list], keys)

    def test_single_request_keeps_service_validation(self):
        for mode in ("delta", "snapshot"):
            with self.subTest(mode=mode), patch.object(self.project, "command", return_value={}) as send:
                self.project.import_documents("notes", [{"id": ["invalid"], "content": "body"}], mode=mode)
                send.assert_called_once()
