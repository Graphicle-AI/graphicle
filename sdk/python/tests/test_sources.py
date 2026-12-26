"""A sync between offset pages must not silently drop or repeat a source."""
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, Project


def page(ids, total, following=None, snapshot="base"):
    return {"files": [{"id": str(i)} for i in ids], "total": total, "next_offset": following,
            "snapshot": snapshot}


class SourcePageTests(unittest.TestCase):
    def setUp(self):
        self.project = Project(Client("http://localhost:8854", "ws", "test"), "project")

    def test_removal_shifts_the_first_unseen_file_onto_the_previous_page(self):
        initial = page(range(500), 502, 500)
        shifted = page([501], 501)
        pages = [initial, shifted, page(range(1, 501), 501, 500), shifted]
        with patch.object(self.project, "files", side_effect=pages) as read:
            found = self.project.sources(prefix="notes")
        self.assertEqual([file["id"] for file in found], [str(i) for i in range(1, 502)])
        self.assertEqual([c.kwargs["offset"] for c in read.call_args_list], [0, 500, 0, 500])
        self.assertTrue(all(c.kwargs["prefix"] == "notes" for c in read.call_args_list))

    def test_replaced_snapshot_and_repeated_ids_restart_even_at_equal_totals(self):
        for last in (page([500], 501, snapshot="new"), page([499], 501)):
            pages = [page(range(500), 501, 500), last, page(["current"], 1, snapshot="new")]
            with self.subTest(last=last), patch.object(self.project, "files", side_effect=pages):
                self.assertEqual(self.project.sources(), [{"id": "current"}])

    def test_continuous_changes_do_not_loop_or_return_a_partial_list(self):
        pages = [page(range(500), 501, 500), page([], 500)] * 2
        with (
            patch.object(self.project, "files", side_effect=pages) as read,
            self.assertRaisesRegex(GraphicleError, "changed"),
        ):
            self.project.sources()
        self.assertEqual(read.call_count, 4)

    def test_older_replies_without_a_snapshot_or_total_still_work(self):
        replies = [{"files": [{"id": "a"}], "next_offset": 1}, {"files": [{"id": "b"}]}]
        with patch.object(self.project, "files", side_effect=replies):
            self.assertEqual(self.project.sources(), [{"id": "a"}, {"id": "b"}])
