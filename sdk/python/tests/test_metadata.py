"""JSON object keys must survive Memory.add and Memory.update without losing a value."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, Memory
from graphicle_sdk.memory import _clean_metadata


class MetadataKeyTests(unittest.TestCase):
    def test_collision_before_registration_or_lookup(self):
        memory = Memory(Client("http://localhost:8854", "ws", "test"))
        for data in ({1: "first", "1": "second"}, {"1": "first", 1: "second"},
                     {"items": [{True: "first", "true": "second"}]},
                     {"nested": {None: "first", "null": "second"}}):
            with self.subTest(data=data), patch.object(memory.client, "request",
                                                       side_effect=AssertionError("network")):
                with self.assertRaisesRegex(ValueError, "duplicate metadata key"):
                    memory.add("hello", user_id="a", metadata=data)
                with self.assertRaisesRegex(ValueError, "duplicate metadata key"):
                    memory.update("project." + "a" * 32, metadata=data)

    def test_keys_are_local_to_an_object_and_keep_the_existing_spelling(self):
        data = {1: True, "children": ({True: "left"}, {"true": "right"}, {None: 2})}
        self.assertEqual(_clean_metadata(data),
                         {"1": True, "children": [{"true": "left"}, {"true": "right"}, {"null": 2}]})
        self.assertIsInstance(data["children"], tuple)
