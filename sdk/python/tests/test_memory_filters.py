"""Metadata filters: operators, AND, OR and NOT, sent to the service and checked by the same rules."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Memory, Project
from graphicle_sdk.memory import SCHEMA, _holds, _where

STORED = {"user_id": "ana", "agent_id": "coach",
          "metadata": {"rank": 2, "share": 0.5, "done": True, "none": None, "topic": "Travel plans",
                       "tags": ["Red", "blue", 3], "nested": {"a": 1}}}


class MemoryFilterTests(unittest.TestCase):
    def holds(self, filters):
        return _holds(_where(filters), STORED)

    def test_operators_compare_values_of_one_type(self):
        for filters, expected in [
            ({"rank": 2}, True), ({"rank": 2.0}, True), ({"rank": "2"}, False), ({"done": 1}, False),
            ({"rank": {"eq": 2}}, True), ({"rank": {"ne": 2}}, False), ({"rank": {"gt": 1, "lt": 3}}, True),
            ({"rank": {"gte": 3}}, False), ({"rank": {"lte": 2}}, True), ({"rank": {"gt": "1"}}, False),
            ({"done": {"gte": 0}}, False), ({"topic": {"gte": "T"}}, True), ({"topic": {"lt": 5}}, False),
            ({"rank": {"in": [1, 2]}}, True), ({"rank": {"nin": [1, 2]}}, False), ({"done": {"in": [1]}}, False),
            ({"topic": {"contains": "Travel"}}, True), ({"topic": {"contains": "travel"}}, False),
            ({"topic": {"icontains": "TRAVEL"}}, True), ({"tags": {"contains": "blue"}}, True),
            ({"tags": {"contains": "Bl"}}, False), ({"tags": {"icontains": "red"}}, True),
            ({"tags": {"contains": 3}}, True), ({"tags": ["Red", "blue", 3]}, True), ({"rank": {"contains": "2"}}, False),
            ({"none": None}, True), ({"none": "*"}, True), ({"none": {"gt": 0}}, False),
        ]:
            self.assertEqual(self.holds(filters), expected, filters)

    def test_a_missing_key_meets_only_the_negative_operators(self):
        for op, value in [("eq", None), ("in", [None]), ("gt", 0), ("lt", 0), ("contains", "x"), ("icontains", "x")]:
            self.assertFalse(self.holds({"absent": {op: value}}), op)
            self.assertTrue(self.holds({"NOT": [{"absent": {op: value}}]}), op)
        self.assertFalse(self.holds({"absent": "*"}))
        self.assertTrue(self.holds({"absent": {"ne": 1}}))
        self.assertTrue(self.holds({"absent": {"nin": [1]}}))

    def test_groups(self):
        self.assertTrue(self.holds({"OR": [{"rank": 9}, {"topic": "*", "done": True}]}))
        self.assertFalse(self.holds({"OR": [{"rank": 9}, {"topic": "*", "done": False}]}))
        self.assertFalse(self.holds({"AND": [{"rank": 2}, {"done": False}]}))
        self.assertFalse(self.holds({"NOT": [{"rank": 9}, {"done": True}]}))  # none of them may hold
        self.assertTrue(self.holds({"NOT": {"rank": 9}, "done": True}))
        self.assertTrue(self.holds({"OR": [{"agent_id": "coach"}, {"agent_id": "cook"}]}))

    def test_what_is_not_a_filter_is_refused(self):
        for bad in ({"rank": {"near": 1}}, {"rank": {}}, {"rank": {"gt": True}}, {"rank": {"gt": [1]}},
                    {"rank": {"in": []}}, {"rank": {"in": "ab"}}, {"topic": {"icontains": 3}}, {"OR": []}, {"OR": {"a": 1, "b": 2}},
                    {"AND": [{}]}, {"NOT": "x"}, {"actor_id": "x"}, {"OR": [{"actor_id": "x"}]},
                    {"rank": float("nan")}):
            with self.assertRaises(ValueError, msg=repr(bad)):
                _where(bad)

    def test_search_sends_the_whole_condition(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        project = Project(client, "proj-1")
        seen = []

        def context(_question, **options):
            seen.append(options)
            return {"evidence": [], "sources": []}

        with patch.object(client, "find_project", return_value=project), \
                patch.object(project, "context", side_effect=context):
            Memory(client).search("x", filters={"user_id": "ana", "rank": {"gte": 2}}, show_expired=True, top_k=3)
            Memory(client).search("x", filters={"user_id": "ana", "run_id": {"in": ["a", "b"]}}, show_expired=True)
            with self.assertRaises(ValueError):  # the operators name no project to search
                Memory(client).search("x", filters={"run_id": {"in": ["a", "b"]}})
            Memory(client).search("x", filters={"user_id": "ana", "run_id": "*"}, show_expired=True)
            with self.assertRaises(ValueError):  # nor does "any run"
                Memory(client).search("x", filters={"run_id": "*"})
            Memory(client).search("x", user_id="ana", run_id="*", show_expired=True)
            Memory(client).search("x", run_id="*", filters={"user_id": "ana", "run_id": "*"}, show_expired=True)
        options, by_run, any_run, *named_run = seen
        self.assertEqual(any_run["where"], {"path": ["run_id"], "op": "exists", "value": True})
        self.assertEqual(any_run["metadata"], {"schema": SCHEMA, "user_id": "ana"})
        for request in named_run:  # an argument is an id, not a filter
            self.assertNotIn("where", request)
            self.assertEqual(request["metadata"], {"schema": SCHEMA, "user_id": "ana", "run_id": "*"})
        self.assertEqual(by_run["where"], {"path": ["run_id"], "op": "in", "value": ["a", "b"]})
        self.assertEqual(by_run["metadata"], {"schema": SCHEMA, "user_id": "ana"})
        self.assertEqual(options["where"], {"path": ["metadata", "rank"], "op": "gte", "value": 2})
        self.assertEqual(options["metadata"], {"schema": SCHEMA, "user_id": "ana"})
        self.assertEqual(options["limit"], 3)

    def test_get_all_reads_a_star_as_any_value_of_an_id(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        project = Project(client, "proj-1", key="memory-api:user_id:ana")
        stored = {"connector:c:proj-1." + "0" * 32: {"user_id": "ana", "run_id": "run-42"},
                  "connector:c:proj-1." + "1" * 32: {"user_id": "ana"}}

        def read(source_id, **_options):
            return {"id": source_id, "content": "user: hi", "metadata": {"schema": SCHEMA, **stored[source_id]}}

        with patch.object(client, "find_project", return_value=project), \
                patch.object(Project, "sources", return_value=[{"id": item} for item in stored]), \
                patch.object(Project, "read_document", side_effect=read):
            for filters in ({"user_id": "ana", "run_id": "*"}, {"user_id": "ana", "AND": [{"run_id": "*"}]}):
                found = Memory(client).get_all(filters=filters)["results"]
                self.assertEqual([item.get("run_id") for item in found], ["run-42"], filters)

    def test_a_ready_context_is_refused_when_the_service_did_not_apply_the_condition(self):
        client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        project = Project(client, "proj-1")
        packet = {"markdown": "ready", "composition": {"tokens": 3}, "filter": {"where": {"any": 1}}}
        seen = []

        def context(_question, **options):
            seen.append(options)
            return packet

        with patch.object(client, "find_project", return_value=project), \
                patch.object(Project, "connectors", return_value=[]), \
                patch.object(Project, "context", side_effect=context):
            memory = Memory(client)
            self.assertEqual(memory.context("x", user_id="ana", max_tokens=900, compose={"outline": 5}),
                             {"context": "ready", "composition": {"tokens": 3}})
            self.assertEqual((seen[0]["max_tokens"], seen[0]["compose"]), (900, {"outline": 5}))
            self.assertIn("where", seen[0])
            packet = {"markdown": "expired text", "filter": {}}
            with self.assertRaises(GraphicleError):
                memory.context("x", user_id="ana")


if __name__ == "__main__":
    unittest.main()
