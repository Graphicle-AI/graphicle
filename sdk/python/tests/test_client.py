import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from graphicle_sdk import Client, Project
from graphicle_sdk.client import _is_loopback


class ClientOriginValidationTests(unittest.TestCase):
    def test_accepts_numeric_ipv4_spellings_that_resolve_to_loopback(self) -> None:
        for host in ("127.1", "0x7f.0.0.1", "0177.0.0.1", "2130706433"):
            with self.subTest(host=host):
                client = Client(f"http://{host}:8854", "workspace-1", "capability")
                self.assertEqual(client.url, f"http://{host}:8854")

        for host in ("192.0.2.1", "0xc0000201", "3221225985"):
            with self.subTest(host=host), self.assertRaisesRegex(ValueError, "loopback"):
                Client(f"http://{host}:8854", "workspace-1", "capability")

    def test_host_that_cannot_be_encoded_is_not_loopback(self) -> None:
        host = "\udc80"
        self.assertFalse(_is_loopback(host))
        with self.assertRaisesRegex(ValueError, "loopback"):
            Client(f"http://{host}:8854", "workspace-1", "capability")
        client = Client(f"https://{host}:8854", "workspace-1", "capability")
        self.assertEqual(client.url, f"https://{host}:8854")


class ClientTimeoutValidationTests(unittest.TestCase):
    INVALID_TIMEOUTS = (
        True,
        False,
        0,
        0.0,
        -1,
        -0.5,
        float("nan"),
        float("inf"),
        float("-inf"),
        "10",
    )

    def test_init_rejects_invalid_timeout(self) -> None:
        for bad in (*self.INVALID_TIMEOUTS, None):
            with self.subTest(timeout=bad):
                with self.assertRaisesRegex(ValueError, "timeout must be finite and positive"):
                    Client("http://127.0.0.1:8854", "workspace-1", "capability", timeout=bad)

    def test_request_rejects_invalid_timeout_before_sending(self) -> None:
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability", timeout=30)
        client._opener = Mock()
        for bad in self.INVALID_TIMEOUTS:
            with self.subTest(timeout=bad):
                with self.assertRaisesRegex(ValueError, "timeout must be finite and positive"):
                    client.request("GET", "/health", timeout=bad)
        client._opener.open.assert_not_called()

    def test_request_rejects_mutated_invalid_client_timeout_before_sending(self) -> None:
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability", timeout=30)
        client._opener = Mock()
        for bad in (*self.INVALID_TIMEOUTS, None):
            client.timeout = bad
            with self.subTest(timeout=bad):
                with self.assertRaisesRegex(ValueError, "timeout must be finite and positive"):
                    client.request("GET", "/health")
        client._opener.open.assert_not_called()

    def test_request_uses_validated_default_and_override_timeouts(self) -> None:
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability", timeout=15)
        response = Mock()
        response.read.return_value = b'{"status": "ok"}'
        client._opener = Mock()
        client._opener.open.return_value.__enter__ = Mock(return_value=response)
        client._opener.open.return_value.__exit__ = Mock(return_value=False)

        self.assertEqual(client.request("GET", "/health"), {"status": "ok"})
        self.assertEqual(client._opener.open.call_args.kwargs["timeout"], 15)

        self.assertEqual(client.request("GET", "/health", timeout=0.5), {"status": "ok"})
        self.assertEqual(client._opener.open.call_args.kwargs["timeout"], 0.5)

    def test_from_session_rejects_invalid_timeout(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data_dir = Path(tmp)
            (data_dir / "local-session.json").write_text(
                json.dumps({"workspace": "ws-1", "capability": "cap-1"}),
                encoding="utf-8",
            )
            for bad in (0, -1.0, True, float("nan"), float("inf")):
                with self.subTest(timeout=bad):
                    with self.assertRaisesRegex(ValueError, "timeout must be finite and positive"):
                        Client.from_session("http://127.0.0.1:8854", data_dir, timeout=bad)


class ProjectImportDocumentsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.project = Project(self.client, "project-1")

    def test_connector_asks_the_service_to_reuse_a_connector_of_that_name(self) -> None:
        with patch.object(self.project, "command", side_effect=[{"connectors": []}, {"id": "conn-9"}]) as command_mock:
            self.assertEqual(self.project.connector("notes"), "conn-9")
            self.assertEqual(self.project.connector("notes"), "conn-9")

        self.assertEqual(command_mock.call_count, 2)
        command_mock.assert_called_with(
            "connector.add", kind="jsonl", name="notes",
            config={"acl": {"workspace_readers": True, "credentials": []}}, reuse=True)

    def test_connector_deleted_through_another_handle_is_looked_up_again(self) -> None:
        connectors = [{"id": "conn-1", "name": "chat", "kind": "jsonl"}]

        def service(operation: str, /, **arguments):
            if operation == "connector.list":
                return {"connectors": list(connectors)}
            if operation == "connector.add":
                connectors.append({"id": "conn-2", "name": arguments["name"], "kind": "jsonl"})
                return {"id": "conn-2"}
            self.assertEqual(operation, "connector.delete")
            connectors[:] = [row for row in connectors if row["id"] != arguments["connector_id"]]
            return {"receipt": {}}

        with patch.object(self.client, "command", side_effect=service):
            deleted = self.project.connector("chat")
            Project(self.client, "project-1").delete_connector(deleted)
            self.assertEqual(self.project.connector("chat"), "conn-2")
            self.assertEqual(self.project.connector("chat"), "conn-2")

    def test_duplicate_ids_across_batches_rejected_before_sending(self) -> None:
        documents = [
            {"id": "duplicate", "content": "first"},
            {"id": "unique", "content": "middle"},
            {"id": "duplicate", "content": "last"},
        ]
        with patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 2), patch.object(
            self.project, "command"
        ) as command_mock:
            with self.assertRaisesRegex(ValueError, "Duplicate imported document ID"):
                self.project.import_documents("conn-1", documents)

        command_mock.assert_not_called()

    def test_duplicate_ids_in_one_batch_rejected_before_sending(self) -> None:
        documents = [
            {"id": "duplicate", "content": "first"},
            {"id": "duplicate", "content": "last"},
        ]
        with patch.object(self.project, "command") as command_mock:
            with self.assertRaisesRegex(ValueError, "Duplicate imported document ID"):
                self.project.import_documents("conn-1", documents)

        command_mock.assert_not_called()

    def test_multibatch_delta_import_sends_deleted_ids_only_on_final_batch(self) -> None:
        calls = []

        def fake_command(operation: str, /, **arguments):
            calls.append((operation, arguments))
            batch_num = len(calls)
            skipped = 1 if batch_num == 2 else 0
            return {
                "imported": len(arguments["documents"]) - skipped,
                "forgotten_skipped": skipped,
                "generation": batch_num,
                "mode": arguments.get("mode", "delta"),
            }

        docs = ({"id": f"d{i}", "content": f"body {i}"} for i in range(5))
        with patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 2), patch.object(
            self.project, "command", side_effect=fake_command
        ):
            result = self.project.import_documents(
                "conn-1",
                docs,
                mode="delta",
                deleted_ids=("old-1", "old-2"),
            )

        self.assertEqual(len(calls), 3)
        for operation, arguments in calls:
            self.assertEqual(operation, "connector.import")
            self.assertEqual(arguments["connector_id"], "conn-1")
            self.assertEqual(arguments["mode"], "delta")
        self.assertEqual([len(args["documents"]) for _, args in calls], [2, 2, 1])
        self.assertNotIn("deleted_ids", calls[0][1])
        self.assertNotIn("deleted_ids", calls[1][1])
        self.assertEqual(calls[2][1]["deleted_ids"], ["old-1", "old-2"])
        self.assertEqual(
            result,
            {
                "imported": 4,
                "forgotten_skipped": 1,
                "generation": 3,
                "mode": "delta",
                "batches": 3,
            },
        )

    def test_non_hashable_id_is_left_for_service_validation(self) -> None:
        with patch.object(
            self.project,
            "command",
            return_value={"imported": 1, "forgotten_skipped": 0},
        ) as command_mock:
            result = self.project.import_documents(
                "conn-1", [{"id": ["not", "hashable"], "content": "body"}]
            )

        command_mock.assert_called_once_with(
            "connector.import",
            connector_id="conn-1",
            documents=[
                {
                    "id": ["not", "hashable"],
                    "title": ["not", "hashable"],
                    "content": "body",
                }
            ],
        )
        self.assertEqual(result["imported"], 1)

    def test_multibatch_byte_limit_sends_generator_deleted_ids_only_on_final_batch(self) -> None:
        calls = []

        def fake_command(operation: str, /, **arguments):
            calls.append((operation, arguments))
            return {"imported": len(arguments["documents"]), "forgotten_skipped": 0}

        docs = [
            {"id": "d1", "content": "a" * 40},
            {"id": "d2", "content": "b" * 40},
            {"id": "d3", "content": "c" * 40},
        ]
        deleted_ids = (doc_id for doc_id in ("stale-1", "stale-2"))
        with patch("graphicle_sdk.client._IMPORT_BYTES", 100), patch.object(
            self.project, "command", side_effect=fake_command
        ):
            result = self.project.import_documents("conn-1", docs, deleted_ids=deleted_ids)

        self.assertEqual(len(calls), 3)
        self.assertNotIn("deleted_ids", calls[0][1])
        self.assertNotIn("deleted_ids", calls[1][1])
        self.assertEqual(calls[2][1]["deleted_ids"], ["stale-1", "stale-2"])
        self.assertEqual(result["imported"], 3)
        self.assertEqual(result["batches"], 3)

    def test_empty_documents_with_deleted_ids_sends_single_request(self) -> None:
        with patch.object(
            self.project,
            "command",
            return_value={"imported": 0, "forgotten_skipped": 0, "generation": 2},
        ) as command_mock:
            result = self.project.import_documents("conn-1", [], deleted_ids=["old-1"])

        command_mock.assert_called_once_with(
            "connector.import",
            connector_id="conn-1",
            documents=[],
            deleted_ids=["old-1"],
        )
        self.assertEqual(result["batches"], 1)
        self.assertEqual(result["imported"], 0)

    def test_snapshot_import_keeps_single_batch_and_normalizes_deleted_ids(self) -> None:
        docs = [{"id": f"d{i}", "content": f"body {i}"} for i in range(3)]
        with patch("graphicle_sdk.client._IMPORT_DOCUMENTS", 2), patch.object(
            self.project,
            "command",
            return_value={"imported": 3, "forgotten_skipped": 0, "mode": "snapshot"},
        ) as command_mock:
            result = self.project.import_documents(
                "conn-1",
                docs,
                mode="snapshot",
                deleted_ids={"old-1"},
            )

        command_mock.assert_called_once_with(
            "connector.import",
            connector_id="conn-1",
            documents=[
                {"id": "d0", "title": "d0", "content": "body 0"},
                {"id": "d1", "title": "d1", "content": "body 1"},
                {"id": "d2", "title": "d2", "content": "body 2"},
            ],
            mode="snapshot",
            deleted_ids=["old-1"],
        )
        self.assertEqual(result["batches"], 1)

    def test_deleted_ids_none_is_omitted(self) -> None:
        with patch.object(
            self.project,
            "command",
            return_value={"imported": 1, "forgotten_skipped": 0},
        ) as command_mock:
            self.project.import_documents(
                "conn-1",
                [{"id": "d1", "content": "body"}],
                deleted_ids=None,
            )

        command_mock.assert_called_once_with(
            "connector.import",
            connector_id="conn-1",
            documents=[{"id": "d1", "title": "d1", "content": "body"}],
        )

    def test_invalid_deleted_ids_rejected_before_consuming_documents_or_sending(self) -> None:
        bad_values = (
            "old-1",
            b"old-1",
            bytearray(b"old-1"),
            {"old-1": True},
            123,
            ["old-1", 42],
            ("old-1", None),
        )
        for bad in bad_values:
            consumed = False

            def docs():
                nonlocal consumed
                consumed = True
                yield {"id": "d1", "content": "body"}

            with self.subTest(deleted_ids=bad), patch.object(
                self.project, "command"
            ) as command_mock:
                with self.assertRaises(TypeError):
                    self.project.import_documents("conn-1", docs(), deleted_ids=bad)
                self.assertFalse(consumed)
                command_mock.assert_not_called()


if __name__ == "__main__":
    unittest.main()
