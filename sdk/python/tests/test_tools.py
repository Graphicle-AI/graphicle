import json
from types import MappingProxyType
import unittest

from graphicle_sdk import Client, GraphiclePermissionError, Project, Tools


class ToolsTests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.project = Project(self.client, "project-1")

    def _tools_with_rpc(self, published, call_handler=None, **options):
        tools = Tools(self.project, **options)

        def fake_rpc(method, params=None):
            if method == "tools/list":
                return {"tools": published}
            if method == "tools/call":
                if call_handler is None:
                    raise AssertionError(f"Unexpected tools/call: {params!r}")
                return call_handler(params)
            raise AssertionError(f"Unexpected MCP method: {method!r}")

        tools._rpc = fake_rpc
        return tools

    def test_tools_hides_missing_read_only_hint_unless_writes_are_enabled(self):
        published = [
            {"name": "read", "annotations": {"readOnlyHint": True}},
            {"name": "write", "annotations": {"readOnlyHint": False}},
            {"name": "unspecified", "annotations": {}},
            {"name": "missing"},
        ]

        safe = self._tools_with_rpc(published)
        self.assertEqual(safe.names(), ["read"])

        opted_in = self._tools_with_rpc(published, include_write=True)
        self.assertEqual(opted_in.names(), ["read", "write", "unspecified", "missing"])

    def test_resolve_treats_blank_strings_and_none_as_empty_arguments(self):
        published = [{"name": "status", "annotations": {"readOnlyHint": True}}]
        seen = []

        def handle_call(params):
            seen.append(params)
            return {"structuredContent": {"ok": True}}

        tools = self._tools_with_rpc(published, handle_call)

        openai_blank = tools.resolve({
            "id": "call_1",
            "type": "function",
            "function": {"name": "status", "arguments": "   \n\t "},
        })
        self.assertEqual(openai_blank, {
            "role": "tool",
            "tool_call_id": "call_1",
            "content": '{"ok": true}',
        })

        responses_empty = tools.resolve({
            "type": "function_call",
            "call_id": "fc_2",
            "name": "status",
            "arguments": "",
        })
        self.assertEqual(responses_empty, {
            "type": "function_call_output",
            "call_id": "fc_2",
            "output": '{"ok": true}',
        })

        anthropic_none = tools.resolve({
            "type": "tool_use",
            "id": "tu_3",
            "name": "status",
            "input": None,
        })
        self.assertEqual(anthropic_none, {
            "type": "tool_result",
            "tool_use_id": "tu_3",
            "content": '{"ok": true}',
        })

        anthropic_mapping = tools.resolve({
            "type": "tool_use",
            "id": "tu_4",
            "name": "status",
            "input": MappingProxyType({}),
        })
        self.assertEqual(anthropic_mapping, {
            "type": "tool_result",
            "tool_use_id": "tu_4",
            "content": '{"ok": true}',
        })

        self.assertEqual(seen, [
            {"name": "status", "arguments": {}},
            {"name": "status", "arguments": {}},
            {"name": "status", "arguments": {}},
            {"name": "status", "arguments": {}},
        ])

    def test_resolve_rejects_falsy_and_truthy_non_object_arguments(self):
        published = [{"name": "status", "annotations": {"readOnlyHint": True}}]
        tools = self._tools_with_rpc(published)

        for bad_input in ([], 0, False, [1], 1, True, "[]", "null", "0", "false"):
            with self.subTest(bad_input=bad_input):
                reply = tools.resolve({
                    "type": "tool_use",
                    "id": "tu_bad",
                    "name": "status",
                    "input": bad_input,
                })
                self.assertEqual(reply["type"], "tool_result")
                self.assertEqual(reply["tool_use_id"], "tu_bad")
                self.assertTrue(reply["is_error"])
                self.assertEqual(
                    json.loads(reply["content"]),
                    {"error": "Tool arguments must be a JSON object"},
                )

    def test_resolve_parses_json_objects_handles_invalid_json_and_propagates_permission_errors(self):
        published = [{"name": "status", "annotations": {"readOnlyHint": True}}]
        seen = []

        def handle_call(params):
            seen.append(params)
            if params["arguments"].get("deny"):
                raise GraphiclePermissionError(403, "Forbidden")
            return {"structuredContent": {"seen": params["arguments"]}}

        tools = self._tools_with_rpc(published, handle_call)

        ok = tools.resolve({
            "id": "call_ok",
            "type": "function",
            "function": {"name": "status", "arguments": '{"limit": 5}'},
        })
        self.assertEqual(json.loads(ok["content"]), {"seen": {"limit": 5}})

        malformed = tools.resolve({
            "type": "function_call",
            "call_id": "fc_bad",
            "name": "status",
            "arguments": "{not-json",
        })
        self.assertEqual(malformed["type"], "function_call_output")
        self.assertIn("error", json.loads(malformed["output"]))

        with self.assertRaises(GraphiclePermissionError):
            tools.resolve({
                "type": "tool_use",
                "id": "tu_denied",
                "name": "status",
                "input": {"deny": True},
            })


if __name__ == "__main__":
    unittest.main()
