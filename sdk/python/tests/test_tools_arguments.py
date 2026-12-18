import unittest
from unittest.mock import Mock

from graphicle_sdk import Tools


class ToolsArgumentsTests(unittest.TestCase):
    def test_call_rejects_non_mapping_arguments(self):
        tools = Tools(Mock())
        tools.names = Mock(return_value=["status"])
        tools._rpc = Mock(side_effect=AssertionError("tools/call must not run"))

        for arguments in ([], 0, False, "", [("limit", 5)]):
            with self.subTest(arguments=arguments), self.assertRaisesRegex(
                TypeError, "arguments must be a dict"
            ):
                tools.call("status", arguments)


if __name__ == "__main__":
    unittest.main()
