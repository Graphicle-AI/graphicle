"""Sessions past their expiration date: hidden from search and lists, kept until deleted."""
import unittest
from datetime import date, datetime, timedelta, timezone
from unittest.mock import patch

from graphicle_sdk import Client, Memory, Project
from graphicle_sdk.memory import SCHEMA, _expiration, _holds, _unexpired

TODAY = datetime.now(timezone.utc).date()
YESTERDAY, TOMORROW = TODAY - timedelta(days=1), TODAY + timedelta(days=1)


class MemoryExpiryTests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        self.memory = Memory(self.client)
        self.project = Project(self.client, "proj-1")

    def test_the_date_is_a_calendar_date(self):
        self.assertEqual(_expiration("2030-01-31"), "2030-01-31")
        self.assertEqual(_expiration(date(2030, 1, 31)), "2030-01-31")
        self.assertEqual(_expiration(datetime(2030, 1, 31, 23)), "2030-01-31")
        west = timezone(timedelta(hours=-5))
        self.assertEqual(_expiration(datetime(2030, 1, 31, 23, tzinfo=west)), "2030-02-01")  # the day in UTC
        self.assertIsNone(_expiration(None))
        for bad in ("soon", "2030-02-30", "", 7, True):
            with self.assertRaises(ValueError, msg=repr(bad)):
                _expiration(bad)

    def test_a_session_is_shown_through_its_last_day(self):
        self.assertFalse(_holds(_unexpired(), {"expiration_date": YESTERDAY.isoformat()}))
        self.assertTrue(_holds(_unexpired(), {"expiration_date": TODAY.isoformat()}))
        self.assertTrue(_holds(_unexpired(), {"expiration_date": TOMORROW.isoformat()}))
        self.assertTrue(_holds(_unexpired(), {}))

    def test_expired_hits_of_an_older_service_do_not_take_the_places_of_others(self):
        # Two expired sessions outrank the live one; this service ignores `where`.
        stored = [("a", YESTERDAY), ("b", YESTERDAY), ("c", TOMORROW)]
        calls = []

        def context(_question, limit, **options):
            calls.append((limit, options.get("where")))
            rows = [(f"connector:conn-1:proj-1.{name * 32}", until) for name, until in stored][:limit]
            return {"evidence": [{"id": source, "text": f"user: {source}", "byte_start": 0} for source, _ in rows],
                    "sources": [{"id": source, "metadata": {"schema": SCHEMA, "user_id": "ana",
                                                            "expiration_date": until.isoformat()}}
                                for source, until in rows]}

        one = [{"id": "conn-1", "name": self.memory.connector_name, "kind": "jsonl"}]
        connectors = patch.object(Project, "connectors", return_value=one)
        connectors.start()
        self.addCleanup(connectors.stop)
        with patch.object(self.client, "find_project", return_value=self.project), \
                patch.object(self.project, "context", side_effect=context):
            hits = self.memory.search("x", user_id="ana", top_k=1)["results"]
            self.assertEqual([(hit["id"], hit["rank"]) for hit in hits], [("proj-1." + "c" * 32, 1)])
            self.assertEqual([limit for limit, _ in calls], [1, 40])
            self.assertEqual(calls[0][1], {"NOT": {"path": ["expiration_date"], "op": "lt",
                                                   "value": TODAY.isoformat()}})
            calls.clear()
        fresh = Memory(self.client)
        with patch.object(self.client, "find_project", return_value=self.project), \
                patch.object(Project, "context", side_effect=context):
            shown = fresh.search("x", user_id="ana", top_k=1, show_expired=True)["results"]
        self.assertEqual([hit["expiration_date"] for hit in shown], [YESTERDAY.isoformat()])
        self.assertEqual(calls, [(1, None)])


if __name__ == "__main__":
    unittest.main()
