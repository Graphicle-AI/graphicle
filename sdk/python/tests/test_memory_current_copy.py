"""A session whose copies in two session connectors differ: every read answers from one of them.

An SDK before 0.1.28 could create two session connectors and then edited one copy only."""
import hashlib
import unittest
from unittest.mock import patch

from graphicle_sdk import Client, GraphicleError, GraphiclePermissionError, Memory

SHARED = {"acl": {"workspace_readers": True, "credentials": []}}


class FakeService:
    """The operations the reads use, over HTTP bodies, with the service's rules for them."""

    def __init__(self):
        self.projects, self.connectors, self.docs, self.versions = [], [], {}, {}
        self.clock = 0
        self.calls = []
        self.may_list_connectors = True

    def tick(self):
        self.clock += 1
        return f"2026-12-01T00:00:00.{self.clock:06d}Z"

    def request(self, method, path, body=None, **_options):
        if method == "GET":
            self.calls.append("projects")
            return self.projects
        operation, arguments = body["operation"], body["arguments"]
        self.calls.append(operation)
        return getattr(self, operation.replace(".", "_"))(arguments)

    def register(self, arguments):
        for row in self.projects:
            if row["project_key"] == arguments["project_key"]:
                return row
        self.projects.append({"id": f"p{len(self.projects)}", "project_key": arguments["project_key"]})
        return self.projects[-1]

    def connector_list(self, _arguments):
        if not self.may_list_connectors:
            raise GraphiclePermissionError(403, "Workspace access denied")
        return {"connectors": self.connectors}

    def connector_add(self, arguments):
        row = {"id": f"c{len(self.connectors)}", "name": arguments["name"], "kind": "jsonl"}
        self.connectors.append(row)
        return row

    def connector_import(self, arguments):
        for document in arguments["documents"]:
            source_id = f"connector:{arguments['connector_id']}:{document['id']}"
            sha256 = hashlib.sha256(document["content"].encode()).hexdigest()
            self.docs[source_id] = dict(document, sha256=sha256, observed_at=self.tick())
            self.versions.setdefault(source_id, {}).setdefault(sha256, (self.tick(), document["content"]))
        return {"imported": len(arguments["documents"]), "forgotten_skipped": 0}

    def files(self, _arguments):
        return {"files": [{"id": key, "sha256": self.docs[key]["sha256"]} for key in sorted(self.docs)],
                "next_offset": None}

    def read(self, arguments):
        document = self.docs.get(arguments["source_id"])
        if document is None:
            raise GraphicleError(400, "Source unavailable")
        text = document["content"]
        return {"id": arguments["source_id"], "title": document["title"], "metadata": document["metadata"],
                "sha256": document["sha256"], "observed_at": document["observed_at"], "recorded_at": None,
                "quote": text, "byte_start": 0, "byte_end": len(text), "total_bytes": len(text), "next_byte": None}

    def document_versions(self, arguments):
        kept = self.versions[f"connector:{arguments['connector_id']}:{arguments['document_id']}"]
        return {"content_included": bool(arguments["include_content"]), "versions": [
            {"sha256": sha256, "created_at": at, "content": text}
            for sha256, (at, text) in sorted(kept.items(), key=lambda entry: entry[1])]}

    def context(self, arguments):
        """Passages are turns; one that two documents share is returned from the first only."""
        asked = set(arguments["question"].lower().split())
        rows, seen = [], set(arguments.get("exclude") or ())
        for key in sorted(set(self.docs) - seen):
            start = 0
            for turn in self.docs[key]["content"].split("\n\n")[:-1]:
                text = turn + "\n\n"
                if text not in seen and asked & set(turn.lower().split()):
                    seen.add(text)
                    rows.append({"id": key, "sha256": self.docs[key]["sha256"], "title": "Conversation",
                                 "text": text, "byte_start": start, "byte_end": start + len(text.encode()),
                                 "total_bytes": len(self.docs[key]["content"].encode())})
                start += len(text.encode())
        rows = rows[:arguments["limit"]]
        applied = {name: arguments[name] for name in ("where", "exclude") if arguments.get(name)}
        return {"filter": applied, "composition": {"tokens": 0} if arguments.get("compose") else None,
                "markdown": "\n".join(row["text"] for row in rows), "evidence": rows,
                "sources": [{"id": key, "metadata": self.docs[key]["metadata"],
                             "observed_at": self.docs[key]["observed_at"]} for key in {row["id"] for row in rows}]}


class CurrentCopyTests(unittest.TestCase):
    def setUp(self):
        self.service = FakeService()
        self.client = Client("http://127.0.0.1:8854", "workspace-1", "capability")
        patcher = patch.object(Client, "request",
                               lambda _client, *args, **kwargs: self.service.request(*args, **kwargs))
        patcher.start()
        self.addCleanup(patcher.stop)
        self.writer = Memory(self.client)
        self.id = self.writer.add("The workshop is Monday", user_id="sam")["results"][0]["id"]
        self.project = self.writer.project_for(user_id="sam")
        self.first = self.writer.connector_id(self.project)

    def copy(self):
        """A second session connector with the same session, as concurrent first adds left it."""
        document = self.service.docs[f"connector:{self.first}:{self.id}"]
        self.second = self.project.command("connector.add", kind="jsonl", name=self.writer.connector_name,
                                           config=SHARED)["id"]
        self.store(self.second, document["content"])

    def store(self, connector, text, metadata=None):
        """What an older SDK did: write one copy."""
        stored = dict(self.service.docs[f"connector:{self.first}:{self.id}"]["metadata"])
        if metadata is not None:
            stored["metadata"] = metadata
        self.project.import_documents(connector, [
            {"id": self.id, "title": "Conversation", "content": text, "metadata": stored}])

    def reads(self, history_too=True):
        """The text each read answers with, in three orders of first call, each by a new object."""
        def search(memory):
            return [hit["memory"] for hit in memory.search("workshop", user_id="sam")["results"]]

        def get_all(memory):
            return [item["memory"] for item in memory.get_all(user_id="sam")["results"]]

        def get(memory):
            return [memory.get(self.id)["memory"]]

        def history(memory):
            return [memory.history(self.id)[-1]["new_memory"]]

        answers = []
        for order in ([search, get, get_all, history], [get_all, history, search, get], [get, search, history, get_all]):
            memory = Memory(self.client)
            answers += [read(memory) for read in order if history_too or read is not history]
        return answers

    def test_every_read_answers_from_the_edited_copy_whichever_it_is(self):
        self.copy()
        for connector, text in [(self.first, "user: The workshop is Friday\n\n"),
                                (self.second, "user: The workshop is Saturday\n\n")]:
            self.store(connector, text)
            self.assertEqual(self.reads(), [[text]] * 12)

    def test_importing_the_outdated_copy_again_unchanged_does_not_make_it_current(self):
        self.copy()
        self.store(self.first, "user: The workshop is Friday\n\n")
        self.store(self.second, "user: The workshop is Monday\n\n")
        self.assertEqual(self.reads(), [["user: The workshop is Friday\n\n"]] * 12)

    def test_an_outdated_copy_is_no_answer_even_when_it_alone_matches(self):
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n")
        self.assertEqual(Memory(self.client).search("Monday", user_id="sam"), {"results": []})
        self.assertIn("No stored excerpt matched", Memory(self.client).prompt("Monday", user_id="sam"))
        # The outdated copy ranks first and takes the only place that was asked for.
        [hit] = Memory(self.client).search("workshop", user_id="sam", top_k=1)["results"]
        self.assertEqual((hit["memory"], hit["rank"]), ("user: The workshop is Friday\n\n", 1))

    def test_an_object_that_knew_one_connector_notices_the_other_in_a_search(self):
        self.copy()  # the writer listed the connectors before this
        self.store(self.second, "user: The workshop is Friday\n\n")
        self.assertEqual([hit["memory"] for hit in self.writer.search("workshop", user_id="sam")["results"]],
                         ["user: The workshop is Friday\n\n"])
        self.assertEqual(self.writer.get(self.id)["memory"], "user: The workshop is Friday\n\n")

    def test_words_that_both_copies_hold_stay_and_are_the_current_copys(self):
        # The service gives a turn that two copies share from one of them: here the outdated one.
        shared = "user: The workshop needs forty chairs\n\n"
        self.store(self.first, "user: The workshop is Monday\n\n" + shared)
        self.copy()
        text = "user: Zoë says the workshop is on Friday\n\n" + shared
        self.store(self.second, text)
        for top_k in (1, 2, 20):
            hits = Memory(self.client).search("workshop", user_id="sam", top_k=top_k)["results"]
            expected = {shared} if top_k == 1 else {shared, text[:-len(shared)]}
            self.assertEqual({hit["memory"] for hit in hits}, expected)
            for hit in hits:
                self.assertEqual(text.encode()[hit["byte_start"]:hit["byte_end"]].decode(), hit["memory"])
                self.assertEqual((hit["hash"], hit["source_id"], hit["total_bytes"]), (
                    hashlib.sha256(text.encode()).hexdigest(), f"connector:{self.second}:{self.id}",
                    len(text.encode())))

    def test_a_copy_edited_back_to_an_old_text_is_read_the_same_by_every_read(self):
        # The service records no version for it, so the other copy's newer text stays current.
        self.copy()
        self.store(self.first, "user: The workshop is Friday\n\n")
        self.store(self.second, "user: The workshop is Sunday\n\n")
        self.store(self.first, "user: The workshop is Monday\n\n")
        self.assertEqual(self.reads(), [["user: The workshop is Sunday\n\n"]] * 12)
        # Without a newer text elsewhere, the copy that was edited and edited back is current.
        self.setUp()
        self.copy()
        self.store(self.first, "user: The workshop is Friday\n\n")
        self.store(self.first, "user: The workshop is Monday\n\n")
        # history() lists each text once, when it was new, so its last entry is not the text now.
        self.assertEqual(self.reads(history_too=False), [["user: The workshop is Monday\n\n"]] * 9)

    def test_copies_with_one_text_answer_with_the_metadata_written_last(self):
        self.copy()
        text = "user: The workshop is Monday\n\n"
        for connector, status in [(self.first, "open"), (self.second, "held"), (self.first, "closed")]:
            self.store(connector, text, {"status": status})
        for order in range(2):
            memory = Memory(self.client)
            if order:
                memory.get(self.id)
            [hit] = memory.search("workshop", user_id="sam")["results"]
            [item] = memory.get_all(user_id="sam")["results"]
            self.assertEqual([row["metadata"] for row in (hit, item, memory.get(self.id))], [{"status": "closed"}] * 3)
            self.assertEqual(hit["source_id"], f"connector:{self.first}:{self.id}")
            for status, count in [("closed", 1), ("held", 0)]:
                filters = {"user_id": "sam", "status": status}
                self.assertEqual(len(memory.search("workshop", filters=filters)["results"]), count)
                self.assertEqual(len(memory.get_all(filters=filters)["results"]), count)

        self.store(self.second, text, {"status": "final"})
        [hit] = Memory(self.client).search("workshop", user_id="sam")["results"]
        self.assertEqual((hit["metadata"], hit["source_id"]),
                         ({"status": "final"}, f"connector:{self.second}:{self.id}"))

    def test_filters_look_at_the_metadata_of_the_copy_that_is_returned(self):
        self.copy()
        self.store(self.first, "user: The workshop is Monday\n\n", {"status": "open"})
        self.store(self.second, "user: The workshop is Friday\n\n", {"status": "closed"})
        memory = Memory(self.client)
        for status, count in [("open", 0), ("closed", 1)]:
            filters = {"user_id": "sam", "status": status}
            self.assertEqual(len(memory.search("workshop", filters=filters)["results"]), count)
            self.assertEqual(len(memory.get_all(filters=filters)["results"]), count)

    def test_an_update_starts_from_the_current_copy_and_brings_both_in_line(self):
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n", {"room": "2"})
        Memory(self.client).update(self.id, metadata={"status": "open"})
        self.assertEqual({row["content"] for row in self.service.docs.values()}, {"user: The workshop is Friday\n\n"})
        self.assertEqual([row["metadata"]["metadata"] for row in self.service.docs.values()],
                         [{"room": "2", "status": "open"}] * 2)

    def test_an_append_starts_from_the_current_copy_and_brings_both_in_line(self):
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n")
        [grown] = Memory(self.client).append(self.id, "Bring chairs")["results"]
        whole = "user: The workshop is Friday\n\nuser: Bring chairs\n\n"
        self.assertEqual(grown["memory"], whole)
        self.assertEqual({row["content"] for row in self.service.docs.values()}, {whole})

    def test_a_repeated_add_and_an_extension_start_from_the_current_copy(self):
        begin = "user: The workshop is Monday\n\n"
        self.copy()
        self.store(self.second, begin + "user: Bring chairs\n\n")  # grown in one copy only
        [again] = Memory(self.client).add("The workshop is Monday", user_id="sam")["results"]
        self.assertEqual((again["event"], again["memory"]), ("UPDATE", begin + "user: Bring chairs\n\n"))
        self.assertEqual({row["content"] for row in self.service.docs.values()}, {again["memory"]})
        self.store(self.second, begin + "user: Bring chairs\n\nuser: And tables\n\n")
        turns = [{"role": "user", "content": text}
                 for text in ("The workshop is Monday", "Bring chairs", "And tables", "And lamps")]
        [grown] = Memory(self.client).add(turns, user_id="sam", extend=True)["results"]
        self.assertEqual((grown["event"], grown["id"]), ("UPDATE", self.id))
        self.assertEqual({row["content"] for row in self.service.docs.values()}, {grown["memory"]})
        # An edited text that is current is not taken for the beginning the other copy still holds.
        self.store(self.first, "user: The workshop is Friday\n\n")
        [added] = Memory(self.client).add(turns, user_id="sam", extend=True)["results"]
        self.assertEqual(added["event"], "ADD")

    def test_a_ready_context_leaves_the_other_copies_out(self):
        reader = Memory(self.client)
        self.assertIn("Monday", reader.context("workshop", user_id="sam")["context"])
        self.assertEqual(self.count(lambda: reader.context("workshop", user_id="sam")), ["context"])
        self.copy()
        self.store(self.first, "user: The workshop is Friday\n\n")
        reader = Memory(self.client)
        ready = reader.context("workshop", user_id="sam")["context"]
        self.assertTrue("Friday" in ready and "Monday" not in ready, ready)
        self.assertEqual(self.count(lambda: reader.context("workshop", user_id="sam")),
                         ["files", "read", "read", "document.versions", "document.versions", "context"])

    def whole_windows(self):
        """Let the service return each document as one passage, as it does for short sessions, also
        the same text from two of them."""
        def context(arguments):
            asked, docs = set(arguments["question"].lower().split()), self.service.docs
            rows = []
            for key in sorted(docs, key=lambda key: key.split(":", 2)[::-1]):
                text = docs[key]["content"]
                if asked & set(text.lower().split()):
                    size = len(text.encode())
                    rows.append({"id": key, "sha256": docs[key]["sha256"], "title": "Conversation", "text": text,
                                 "byte_start": 0, "byte_end": size, "total_bytes": size})
            rows = rows[:arguments["limit"]]
            return {"evidence": rows,
                    "sources": [{"id": row["id"], "metadata": docs[row["id"]]["metadata"]} for row in rows]}
        self.service.context = context

    def test_a_copy_that_only_grew_gives_one_excerpt(self):
        grown = "user: The workshop is Monday\n\nuser: Bring chairs\n\n"
        for grew in ("first", "second"):
            self.setUp()
            self.whole_windows()
            self.copy()
            self.store(getattr(self, grew), grown)
            hits = Memory(self.client).search("workshop", user_id="sam")["results"]
            self.assertEqual([hit["memory"] for hit in hits], [grown])

    def test_repeats_from_a_second_copy_do_not_take_the_place_of_other_sessions(self):
        self.whole_windows()
        ids = [self.id] + [self.writer.add(f"The workshop needs {what}", user_id="sam")["results"][0]["id"]
                           for what in ("chairs", "tables")]
        self.copy()
        for memory_id in ids[1:]:
            document = self.service.docs[f"connector:{self.first}:{memory_id}"]
            self.project.import_documents(self.second, [
                dict(id=memory_id, **{name: document[name] for name in ("title", "content", "metadata")})])
        reader = Memory(self.client)
        hits = reader.search("workshop", user_id="sam", top_k=3)["results"]
        self.assertEqual({hit["id"] for hit in hits}, set(ids))
        # Not all places were taken: there is nothing more to look for.
        self.assertEqual(self.count(lambda: reader.search("workshop", user_id="sam", top_k=20)).count("context"), 1)

    def test_without_a_record_of_versions_the_copy_imported_last_is_current(self):
        def no_record(_arguments):
            raise GraphicleError(400, "Unknown operation")
        self.service.document_versions = no_record
        self.copy()
        for connector, text in [(self.second, "user: The workshop is Friday\n\n"),
                                (self.first, "user: The workshop is Sunday\n\n")]:
            self.store(connector, text)
            self.assertEqual(self.reads(history_too=False), [[text]] * 9)

    def test_a_key_that_found_no_connector_yet_looks_again(self):
        self.service.may_list_connectors = False
        documents, self.service.docs = self.service.docs, {}
        reader = Memory(self.client)
        reader.context("workshop", user_id="sam", compose=False)
        self.service.docs = documents
        self.service.may_list_connectors = True
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n")
        self.service.may_list_connectors = False
        self.assertEqual(reader.search("Monday", user_id="sam"), {"results": []})

    def test_a_ready_context_names_no_more_sources_than_a_request_may(self):
        self.copy()
        asked = []
        reader = Memory(self.client)
        with patch.object(Memory, "_other_copies", lambda *_: [f"connector:c1:{n}" for n in range(1500)]), \
                patch.object(self.service, "context", lambda arguments: asked.append(arguments) or {
                    "filter": {name: arguments[name] for name in ("where", "exclude")},
                    "composition": {}, "markdown": ""}):
            reader.context("workshop", user_id="sam")
        self.assertEqual(len(asked[0]["exclude"]), 1000)

    def test_reads_write_nothing(self):
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n")
        self.service.calls.clear()
        self.reads()
        self.assertEqual(set(self.service.calls) & {"connector.import", "connector.add", "source.forget"}, set())

    def count(self, read):
        self.service.calls.clear()
        read()
        return self.service.calls[:]

    def test_requests_with_one_session_connector(self):
        # The object that wrote the session knows its connector: one request, as before.
        self.assertEqual(self.count(lambda: self.writer.search("workshop", user_id="sam")), ["context"])
        reader = Memory(self.client)

        def search():
            return reader.search("workshop", user_id="sam")

        self.assertEqual(self.count(search), ["projects", "context", "connector.list"])  # once per project
        self.assertEqual(self.count(search), ["context"])
        self.assertEqual(self.count(lambda: reader.get(self.id)), ["read", "read"])
        self.assertEqual(self.count(lambda: reader.get_all(user_id="sam")), ["files", "read"])
        self.assertEqual(self.count(lambda: reader.history(self.id)), ["read", "document.versions"])
        # Nothing found, nothing to check.
        self.assertEqual(self.count(lambda: Memory(self.client).search("nothing", user_id="sam")),
                         ["projects", "context"])

    def test_requests_with_two_session_connectors(self):
        self.copy()
        reader = Memory(self.client)
        reader.search("workshop", user_id="sam")
        same = ["context", "files", "read", "read"]
        self.assertEqual(self.count(lambda: reader.search("workshop", user_id="sam")), same)
        self.store(self.second, "user: The workshop is Friday\n\n")
        # The current copy is read whole to see whether it still says what the outdated one said.
        differ = same + ["document.versions"] * 2 + ["read"]
        # Fewer results than asked for, and an outdated one left out: one more look.
        self.assertEqual(self.count(lambda: reader.search("workshop", user_id="sam")), differ + ["context"])
        self.assertEqual(self.count(lambda: reader.search("workshop", user_id="sam", top_k=40)), differ)

    def test_a_key_that_may_not_list_connectors_reads_the_current_copy(self):
        self.copy()
        self.store(self.second, "user: The workshop is Friday\n\n")
        self.service.may_list_connectors = False
        texts = self.reads()
        self.assertEqual(texts, [["user: The workshop is Friday\n\n"]] * 12)
        reader = Memory(self.client)
        with self.assertRaises(GraphiclePermissionError):
            reader.connector_id(self.project)

    def test_such_a_key_asks_once_when_there_is_one_connector(self):
        self.service.may_list_connectors = False
        reader = Memory(self.client)

        def search():
            return reader.search("workshop", user_id="sam")

        self.assertEqual(self.count(search), ["projects", "context", "connector.list", "files"])
        self.assertEqual(self.count(search), ["context"])


if __name__ == "__main__":
    unittest.main()
