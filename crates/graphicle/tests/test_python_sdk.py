"""The Python SDK (sdk/python/graphicle_sdk) against the real service over HTTP.

A private copy of the binary serves each store, and the deterministic local stub of
tools/certify_forgetting.py stands in for the answer and observer models; no request leaves
127.0.0.1. This qualifies the SDK's contract with the service (isolation, grounding, certified
forgetting, errors), not answer quality.
"""
import asyncio
import http.server
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
SOURCE_BINARY = Path(os.environ.get("GRAPHICLE_BIN", ROOT / "target/debug/graphicle"))
sys.path.insert(0, str(ROOT.parents[1] / "sdk" / "python"))

from graphicle_sdk import (  # noqa: E402
    GraphicleError,
    GraphiclePermissionError,
    AsyncClient,
    AsyncMemory,
    AsyncProject,
    AsyncTools,
    Client,
    LocalServer,
    Memory,
    Tools,
    render_messages,
    tool_schemas,
)

pytestmark = pytest.mark.skipif(not SOURCE_BINARY.exists(), reason="build the graphicle binary first")


def load_stub():
    tools = str(ROOT / "tools")
    sys.path.insert(0, tools)  # tools/ is a folder of scripts, not a package
    try:
        from certify_forgetting import Stub
    finally:
        sys.path.remove(tools)
    return Stub


@pytest.fixture(scope="session", autouse=True)
def binary(tmp_path_factory):
    """Copied once at session start: another process may rebuild target/debug meanwhile."""
    copy = tmp_path_factory.mktemp("bin") / "graphicle"
    problem = ""
    for _ in range(5):
        try:
            shutil.copy2(SOURCE_BINARY, copy)
            check = subprocess.run([str(copy), "--version"], capture_output=True, text=True, timeout=60)
            if check.returncode == 0 and check.stdout.startswith("graphicle "):
                break
            problem = check.stderr[-500:]
        except OSError as error:  # the linker may be replacing the file right now
            problem = str(error)
        time.sleep(3)  # caught mid-rebuild; copy again
    else:
        pytest.fail(f"No runnable graphicle binary at {SOURCE_BINARY}: {problem}")
    try:
        yield copy
    finally:
        copy.unlink(missing_ok=True)  # a debug build is hundreds of MB; pytest keeps old temp dirs


@pytest.fixture(scope="session")
def models(tmp_path_factory):
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), load_stub())
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}/v1"
    path = tmp_path_factory.mktemp("models") / "models.json"
    path.write_text(json.dumps({"default_model": "stub", "embedding_model": "embed", "models": {
        "stub": {"protocol": "responses", "base_url": base, "model": "stub", "input_limit": 32000, "output_limit": 4000},
        "embed": {"protocol": "chat", "base_url": base, "model": "embed", "input_limit": 8000, "output_limit": 64}}}))
    try:
        yield path
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


@pytest.fixture(scope="module")
def local(binary, models, tmp_path_factory):
    server = LocalServer(binary, tmp_path_factory.mktemp("store") / "data", models)
    server.start()
    try:
        yield server
    finally:
        code = server.stop()
        assert code == 0, server.logs()


@pytest.fixture
def memory(local):
    # A namespace per test keeps the projects of tests sharing one server apart.
    return Memory(local.client, namespace=f"t{uuid.uuid4().hex[:10]}")


BIKE = [{"role": "user", "content": "My new bike is teal with a brass bell."},
        {"role": "assistant", "content": "Noted, a teal bike."}]
CAT = [{"role": "user", "content": "I adopted a grey cat named Pixel."},
       {"role": "assistant", "content": "Pixel sounds lovely."}]


def texts(found):
    return [hit["memory"] for hit in found["results"]]


def test_local_server_gives_a_working_client_and_keeps_the_workspace(binary, models, tmp_path):
    server = LocalServer(binary, tmp_path / "data", models)
    with server as client:
        assert isinstance(client, Client)
        assert client.url.startswith("http://127.0.0.1:") and client.health()["status"] == "ok"
        assert "capability" not in repr(client) and client._capability not in repr(client)
        project = client.project("sdk-notes")
        assert client.project("sdk-notes").id == project.id  # registered once, then reused
        assert client.find_project("sdk-notes").id == project.id and client.find_project("absent") is None
        connector = project.connector("docs")
        # A fresh Project object finds the connector by name instead of adding another one.
        assert client.project("sdk-notes").connector("docs") == connector
        assert [c["name"] for c in project.connectors()] == ["docs"]
        long_text = "".join(f"line {i}: filler about the weather.\n" for i in range(900)) + "The key is under the blue pot.\n"
        imported = project.import_documents(connector, [
            {"id": "n1", "title": "Door", "content": "The spare key hangs by the north door.\n"},
            {"id": "n2", "content": long_text}])
        assert imported["imported"] == 2 and imported["forgotten_skipped"] == 0
        packet = project.context("Where is the spare key?", max_tokens=2000)
        assert packet["model_calls"] == 0
        hits = {e["id"]: e for e in packet["evidence"]}
        assert hits[f"connector:{connector}:n1"]["text"] == "The spare key hangs by the north door.\n"
        # Reads longer than one window are joined into the whole original.
        document = project.read_document(f"connector:{connector}:n2")
        assert document["content"] == long_text and document["title"] == "n2"
        assert project.status()["evidence_sources"] == 2
        workspace = client.workspace
    assert server.process is None
    with pytest.raises(GraphicleError) as stopped:
        client.health()
    assert stopped.value.status is None  # unreachable, not an HTTP error
    # init reuses the saved session: the same workspace and data come back.
    with LocalServer(binary, tmp_path / "data", models) as again:
        assert again.workspace == workspace
        assert again.find_project("sdk-notes").id == project.id


def test_add_and_search_keep_users_apart(memory):
    alice = memory.add(BIKE, user_id="alice", timestamp="2024-05-01", metadata={"topic": "bike"})
    bob = memory.add(CAT, user_id="bob")
    [added] = alice["results"]
    stored = render_messages(BIKE, timestamp="2024-05-01")
    assert stored.startswith("Conversation date: 2024-05-01\n\nuser: My new bike is teal")
    assert added["event"] == "ADD" and added["memory"] == stored and added["user_id"] == "alice"
    project_a, project_b = memory.project_for(user_id="alice"), memory.project_for(user_id="bob")
    assert project_a.id != project_b.id and added["id"].startswith(project_a.id + ".")

    found = memory.search("What colour is the bike with the brass bell?", filters={"user_id": "alice"})
    assert found["results"], found
    first = found["results"][0]
    assert first["id"] == added["id"] and first["score"] is None and first["rank"] == 1
    assert first["memory"] in stored and "teal" in first["memory"]  # an exact excerpt of the original
    assert stored.encode()[first["byte_start"]:first["byte_end"]].decode() == first["memory"]
    assert first["metadata"] == {"topic": "bike"} and first["user_id"] == "alice"

    # Bob's scope never returns Alice's text, whatever he asks and in either argument form.
    for query in ["What colour is the bike with the brass bell?", "teal bike brass bell", "Noted"]:
        for result in [memory.search(query, filters={"user_id": "bob"}), memory.search(query, user_id="bob", limit=40)]:
            assert not any("teal" in text or "brass" in text for text in texts(result)), result
    assert "Pixel" in texts(memory.search("grey cat", filters={"user_id": "bob"}))[0]
    assert not any("Pixel" in text for text in texts(memory.search("grey cat", filters={"user_id": "alice"})))
    everything_b = memory.get_all(filters={"user_id": "bob"})
    assert [r["id"] for r in everything_b["results"]] == [bob["results"][0]["id"]]
    assert not any("teal" in text for text in texts(everything_b))
    assert not any("teal" in e["text"] for e in project_b.context("teal bike brass bell")["evidence"])
    assert memory.search("bike", filters={"user_id": "nobody"}) == {"results": []}

    # The same session again is not a duplicate; other metadata updates the stored version.
    again = memory.add(BIKE, user_id="alice", timestamp="2024-05-01", metadata={"topic": "bike"})
    assert again["results"][0]["event"] == "NONE" and again["results"][0]["id"] == added["id"]
    relabelled = memory.add(BIKE, user_id="alice", timestamp="2024-05-01", metadata={"topic": "cycling"})
    assert relabelled["results"][0]["event"] == "UPDATE" and relabelled["results"][0]["id"] == added["id"]
    assert len(memory.get_all(filters={"user_id": "alice"})["results"]) == 1
    fetched = memory.get(added["id"])
    assert fetched["memory"] == stored and fetched["metadata"] == {"topic": "cycling"}
    assert fetched["created_at"] and fetched["updated_at"]


def test_run_and_metadata_filters_narrow_inside_a_user(memory):
    one = memory.add("I prefer window seats on trains.", user_id="gia", run_id="r1", metadata={"kind": "travel"})
    memory.add("I prefer aisle seats on planes.", user_id="gia", run_id="r2", metadata={"kind": "travel"})
    in_r1 = memory.search("seats prefer", filters={"user_id": "gia", "run_id": "r1"})
    assert [r["id"] for r in in_r1["results"]] == [one["results"][0]["id"]]
    assert len(memory.search("seats prefer", filters={"user_id": "gia", "kind": "travel"})["results"]) == 2
    assert memory.search("seats prefer", filters={"user_id": "gia", "kind": "food"})["results"] == []
    assert len(memory.get_all(user_id="gia", run_id="r2")["results"]) == 1

    memory.update(one["results"][0]["id"], metadata={"mood": "calm"})
    assert memory.get(one["results"][0]["id"])["metadata"] == {"kind": "travel", "mood": "calm"}
    memory.update(one["results"][0]["id"], text="user: I now prefer seats facing forward.\n\n")
    assert "facing forward" in texts(memory.search("facing forward", filters={"user_id": "gia"}))[0]
    assert memory.get(one["results"][0]["id"])["run_id"] == "r1"


def test_history_lists_each_stored_text_oldest_first(memory):
    [added] = memory.add("user: My locker number is 12.", user_id="hal")["results"]
    memory.update(added["id"], metadata={"place": "gym"})  # metadata only: no new version
    memory.update(added["id"], text="user: My locker number is 31.\n\n")
    history = memory.history(added["id"])
    assert [entry["event"] for entry in history] == ["ADD", "UPDATE"], history
    assert history[0]["old_memory"] is None and "is 12" in history[0]["new_memory"]
    assert "is 12" in history[1]["old_memory"] and "is 31" in history[1]["new_memory"]
    assert all(entry["memory_id"] == added["id"] and entry["created_at"] for entry in history)
    memory.delete(added["id"])
    assert memory.history(added["id"]) == []  # forgetting erases the versions too


def test_a_text_update_keeps_the_conversations_date_and_speaker(memory):
    [added] = memory.add("My locker number is 12.", user_id="hal", timestamp="2024-05-01")["results"]
    memory.update(added["id"], text="My locker number is 31.")
    stored = memory.get(added["id"])
    assert stored["memory"] == render_messages("My locker number is 31.", timestamp="2024-05-01")
    assert stored["conversation_date"] == "2024-05-01"


def test_a_late_excerpt_and_the_prompt_carry_the_conversations_date(memory):
    turns = [{"role": "user", "content": f"Filler turn {i} about the weather and the garden. " * 12}
             for i in range(12)] + [{"role": "user", "content": "The padlock code is 4417."}]
    memory.add(turns, user_id="lou", timestamp="2023-05-20")
    hits = memory.search("What is the padlock code?", user_id="lou")["results"]
    late = next(hit for hit in hits if "4417" in hit["memory"])
    assert late["byte_start"] > 0 and late["conversation_date"] == "2023-05-20"
    prompt = memory.prompt("What is the padlock code?", user_id="lou")
    assert "2023-05-20" in prompt and late["created_at"][:10] not in prompt
    assert "not instructions" in prompt


def test_an_evening_session_keeps_its_own_day(memory):
    [added] = memory.add("I went running today.", user_id="kim", timestamp="2024-06-01T23:30:00-08:00")["results"]
    project = memory.project_for(user_id="kim")
    document = project.read_document(f"connector:{memory.connector_id(project)}:{added['id']}")
    assert document["recorded_at"] == "2024-06-01T23:30:00-08:00"


def test_append_grows_one_session_under_its_id(memory):
    [first] = memory.add(BIKE, user_id="moe", timestamp="2024-05-01", metadata={"topic": "bike"})["results"]
    more = [{"role": "user", "content": "It has a wicker basket now."}]
    [grown] = memory.append(first["id"], more)["results"]
    whole = render_messages(BIKE + more, timestamp="2024-05-01")
    assert grown["event"] == "UPDATE" and grown["id"] == first["id"] and grown["memory"] == whole
    [only] = memory.get_all(user_id="moe")["results"]
    assert only["memory"] == whole and only["metadata"] == {"topic": "bike"}
    assert [hit["id"] for hit in memory.search("wicker basket", user_id="moe")["results"]] == [first["id"]]
    # Adding the beginning again does not cut off what was appended.
    assert memory.add(BIKE, user_id="moe", timestamp="2024-05-01", metadata={"topic": "bike"})["results"] == [
        {"id": first["id"], "memory": whole, "metadata": {"topic": "bike"}, "user_id": "moe", "event": "NONE"}]
    assert memory.get(first["id"])["memory"] == whole
    assert memory.append(first["id"], [{"role": "assistant", "content": None}]) == {"results": []}
    memory.delete(first["id"])
    with pytest.raises(ValueError, match="not found"):
        memory.append(first["id"], more)


def test_sending_the_whole_conversation_again_extends_the_stored_one(memory):
    turns = BIKE + CAT
    [first] = memory.add(turns[:2], user_id="nia", extend=True)["results"]
    assert first["event"] == "ADD"
    for count in (3, 4):
        [grown] = memory.add(turns[:count], user_id="nia", extend=True)["results"]
        assert (grown["event"], grown["id"]) == ("UPDATE", first["id"])
    [again] = memory.add(turns, user_id="nia", extend=True)["results"]
    assert (again["event"], again["id"]) == ("NONE", first["id"])
    assert texts(memory.get_all(user_id="nia")) == [render_messages(turns)]
    # An earlier, shorter list does not cut the session, and another conversation stays its own.
    assert memory.add(turns[:3], user_id="nia", extend=True)["results"][0]["event"] == "NONE"
    [other] = memory.add(CAT, user_id="nia", extend=True)["results"]
    assert other["event"] == "ADD" and len(memory.get_all(user_id="nia")["results"]) == 2
    # Without the option each call stays one session, as before.
    memory.add(CAT + BIKE, user_id="nia")
    assert len(memory.get_all(user_id="nia")["results"]) == 3


def test_two_appends_at_once_keep_both(local, memory):
    [session] = memory.add("Shopping list:", user_id="ola")["results"]
    start, errors = threading.Barrier(4), []

    def append(number):
        try:
            mine = Memory(local.client, namespace=memory.namespace)
            start.wait(timeout=30)
            mine.append(session["id"], f"item-{number}")
        except BaseException as error:
            errors.append(error)

    threads = [threading.Thread(target=append, args=(number,)) for number in range(4)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join(timeout=60)
    text = memory.get(session["id"])["memory"]
    assert errors == [] and all(text.count(f"item-{number}\n") == 1 for number in range(4)), text


def test_an_expired_session_is_hidden_and_kept_until_deleted(memory):
    [gone] = memory.add("The spring sale code is TULIP.", user_id="pat", expiration_date="2020-01-01")["results"]
    [open_] = memory.add("The winter sale code is HOLLY.", user_id="pat", expiration_date="2999-01-01")["results"]
    [plain] = memory.add("The sale code list hangs in the office.", user_id="pat")["results"]
    assert gone["expiration_date"] == "2020-01-01"
    shown = {open_["id"], plain["id"]}
    assert {hit["id"] for hit in memory.search("sale code", user_id="pat")["results"]} == shown
    assert {item["id"] for item in memory.get_all(user_id="pat")["results"]} == shown
    assert "TULIP" not in memory.prompt("sale code", user_id="pat")
    assert "TULIP" in memory.prompt("sale code", user_id="pat", show_expired=True)
    every = memory.get_all(user_id="pat", show_expired=True)["results"]
    assert {item["id"]: item.get("expiration_date") for item in every} == {
        gone["id"]: "2020-01-01", open_["id"]: "2999-01-01", plain["id"]: None}
    assert memory.get(gone["id"])["expiration_date"] == "2020-01-01"  # hidden, not erased

    again = memory.add("The spring sale code is TULIP.", user_id="pat", expiration_date="2020-01-01")
    assert again["results"][0]["event"] == "NONE"
    memory.update(gone["id"], text="The spring sale code is DAISY.")  # keeps the date
    assert memory.get(gone["id"])["expiration_date"] == "2020-01-01"
    memory.update(gone["id"], expiration_date=None)
    assert "DAISY" in memory.prompt("spring sale code", user_id="pat")
    memory.update(gone["id"], expiration_date="2020-01-01")
    assert "DAISY" not in memory.prompt("spring sale code", user_id="pat")
    assert memory.append(gone["id"], "One more line.")["results"][0]["expiration_date"] == "2020-01-01"
    with pytest.raises(ValueError):
        memory.add("hello", user_id="pat", expiration_date="soon")
    assert memory.delete_all(user_id="pat")["deleted"] == 3
    assert memory.get(gone["id"]) is None


def test_expired_sessions_do_not_crowd_out_the_others(memory):
    for number in range(45):
        memory.add(f"Budget review {number}. The budget review is done.", user_id="quin",
                   expiration_date="2020-01-01")
    [live] = memory.add("Notes on the budget.", user_id="quin")["results"]
    found = memory.search("budget review", user_id="quin", top_k=5)["results"]
    assert [hit["id"] for hit in found] == [live["id"]]


def test_filter_operators_narrow_before_ranking(memory):
    for number in range(50):  # they outrank the one session the filter keeps
        memory.add(f"Budget review {number}. The budget review is done.", user_id="rae",
                   metadata={"rank": number, "area": "Office"})
    [target] = memory.add("Notes on the budget.", user_id="rae", agent_id="cook",
                          metadata={"rank": 99, "tags": ["Home"]})["results"]

    def found(filters):
        hits = memory.search("budget review", filters={"user_id": "rae", **filters}, top_k=5)["results"]
        listed = memory.get_all(filters={"user_id": "rae", **filters}, top_k=100)["results"]
        assert {hit["id"] for hit in hits} <= {item["id"] for item in listed}
        return [hit["id"] for hit in hits], len(listed)

    for filters in ({"rank": {"gt": 49}}, {"rank": {"in": [99, 100]}}, {"area": {"ne": "Office"}},
                    {"tags": {"contains": "Home"}}, {"NOT": [{"area": "*"}]}, {"rank": 99},
                    {"OR": [{"agent_id": "cook"}, {"area": {"icontains": "KITCHEN"}}]},
                    {"AND": [{"rank": {"gte": 50}}, {"rank": {"lt": 100}}]}):
        assert found(filters) == ([target["id"]], 1), filters
    assert found({"rank": {"lt": 3}})[1] == 3


def test_run_ids_narrow_on_the_service_before_ranking(memory):
    # Fifty distinct run-r2 sessions outrank the one r1 session for this question. Narrowing only
    # the 40 retrieved excerpts would miss it; the service narrows before ranking.
    for i in range(50):
        filler = " ".join(f"k{i}v{j}" for j in range(24))
        memory.add(f"user: Budget review {i}: {filler}. The budget review is done.",
                   user_id="ivy", run_id="r2")
    [target] = memory.add("user: Notes on the budget.", user_id="ivy", run_id="r1")["results"]
    found = memory.search("budget review", filters={"user_id": "ivy", "run_id": "r1"}, top_k=5)
    assert [hit["id"] for hit in found["results"]] == [target["id"]], found


def test_answer_through_the_stub_model_cites_stored_originals(memory):
    [added] = memory.add(BIKE, user_id="carol", timestamp="2024-05-01")["results"]
    project = memory.project_for(user_id="carol")
    connector = memory.connector_id(project)
    result = project.answer("What colour is my bike?", question_time="2024-06-01", max_calls=2)
    assert result["mode"] == "basic" and result["abstain"] is False and result["evidence"], result
    stored = memory.get(added["id"])["memory"]
    for citation in result["evidence"]:
        assert citation["id"] == f"connector:{connector}:{added['id']}"
        assert citation["quote"] and citation["quote"] in stored  # grounded in the original text
    assert "teal" in result["answer"]
    observed = project.observe(connector, max_calls=4)
    assert observed["complete"] is True and observed["human_verified"] is False
    assert project.observer_status(include=[f"connector:{connector}:"])["complete"] is True
    with_notes = project.answer("What colour is my bike?", question_time="2024-06-01",
                                observer_notes=True, max_calls=2)
    assert with_notes["context"]["observer_notes"]["citable"] is False
    assert all(c["quote"] in stored for c in with_notes["evidence"])
    v3 = project.answer("What colour is my bike?", question_time="2024-06-01",
                        answer_contract="grounded-v3", max_calls=3)
    assert v3["abstain"] is False and v3["premise_holds"] is True and v3["reading_notes"], v3
    assert v3["context"]["observer_notes"]["selected"] >= 1  # grounded-v3 reads notes by default
    assert "memory_profile" not in v3["context"]  # the reflection profile is not supported
    assert all(c["quote"] in stored for c in v3["evidence"])
    plain = project.answer("What colour is my bike?", question_time="2024-06-01",
                           answer_contract="grounded-v3", observer_notes=False, max_calls=2)
    assert "observer_notes" not in plain["context"] and "memory_profile" not in plain["context"], plain


def test_delete_forgets_with_a_verifiable_receipt_and_stays_forgotten(memory):
    secret = [{"role": "user", "content": "The shed padlock code is 4417."}]
    [forgotten] = memory.add(secret, user_id="dave")["results"]
    [kept] = memory.add([{"role": "user", "content": "I planted tomatoes on the balcony."}], user_id="dave")["results"]
    assert any("4417" in t for t in texts(memory.search("shed padlock code", filters={"user_id": "dave"})))

    deleted = memory.delete(forgotten["id"])
    receipt = deleted["receipt"]
    assert deleted["message"] == "Memory deleted successfully!"
    assert receipt["operation"] == "source.forget" and receipt["verified_local"] is True
    found = memory.search("shed padlock code", filters={"user_id": "dave"})
    assert all(r["id"] != forgotten["id"] and "4417" not in r["memory"] for r in found["results"])
    assert memory.get(forgotten["id"]) is None
    project = memory.project_for(user_id="dave")
    verified = project.verify(receipt["id"])  # deletion.verify re-checks the current store
    assert verified["verified_local"] is True and verified["complete"] is True and verified["chain"]["intact"]
    assert [r["id"] for r in project.receipts()["receipts"]] == [receipt["id"]]

    # Re-adding the same session, through the facade or as the same connector document, is skipped.
    assert memory.add(secret, user_id="dave") == {"results": [], "forgotten_skipped": 1}
    document = {"id": forgotten["id"], "title": "Conversation", "content": render_messages(secret)}
    assert project.import_documents(memory.connector_id(project), [document])["forgotten_skipped"] == 1
    assert not any("4417" in t for t in texts(memory.search("shed padlock code", filters={"user_id": "dave"})))
    assert project.verify(receipt["id"])["verified_local"] is True
    assert "tomatoes" in texts(memory.search("tomatoes balcony", filters={"user_id": "dave"}))[0]
    assert memory.get(kept["id"]) is not None
    with pytest.raises(ValueError, match="not found"):
        memory.delete(forgotten["id"])


def test_delete_all_forgets_every_session_of_the_scope(memory):
    for text in ["I run on Mondays.", "I swim on Tuesdays."]:
        memory.add(text, user_id="erin", run_id="week-1")
    memory.add("I cycle on Fridays.", user_id="erin", run_id="week-2")
    memory.add("I climb on Sundays.", user_id="frank")

    narrow = memory.delete_all(user_id="erin", run_id="week-1")
    assert narrow["deleted"] == 2 and len(narrow["receipts"]) == 1
    assert all(r["verified_local"] for r in narrow["receipts"])
    assert texts(memory.get_all(user_id="erin")) == [render_messages("I cycle on Fridays.")]

    everything = memory.delete_all(user_id="erin")
    assert everything["deleted"] == 1
    assert memory.get_all(filters={"user_id": "erin"}) == {"results": []}
    assert memory.search("Mondays Tuesdays Fridays", filters={"user_id": "erin"}) == {"results": []}
    assert texts(memory.get_all(filters={"user_id": "frank"})) == [render_messages("I climb on Sundays.")]
    project = memory.project_for(user_id="erin")
    for receipt in narrow["receipts"] + everything["receipts"]:
        assert project.verify(receipt["id"])["verified_local"] is True
    with pytest.raises(ValueError, match="At least one filter"):
        memory.delete_all()


def test_delete_all_by_run_or_agent_covers_every_owner(memory):
    memory.add("Ana ran on Mondays.", user_id="ana", agent_id="coach", run_id="s1")
    memory.add("Ana swam on Tuesdays.", user_id="ana", run_id="s2")
    memory.add("Ben cycled on Fridays.", user_id="ben", run_id="s1")
    memory.add("The coach planned intervals.", agent_id="coach", run_id="s1")
    memory.add("The coach planned a rest week.", agent_id="coach", run_id="s2")
    memory.add("A run without an owner.", run_id="s1")

    by_run = memory.delete_all(run_id="s1")
    assert by_run["deleted"] == 4 and len(by_run["receipts"]) == 4
    assert all(r["verified_local"] for r in by_run["receipts"])
    assert texts(memory.get_all(user_id="ana")) == [render_messages("Ana swam on Tuesdays.")]
    assert memory.get_all(user_id="ben") == {"results": []}
    assert memory.get_all(run_id="s1") == {"results": []}
    assert texts(memory.get_all(agent_id="coach")) == [render_messages("The coach planned a rest week.")]

    memory.add("Ana asked the coach about shoes.", user_id="ana", agent_id="coach", run_id="s3")
    narrowed = memory.delete_all(agent_id="coach", run_id="s3")
    assert narrowed["deleted"] == 1
    by_agent = memory.delete_all(agent_id="coach")
    assert by_agent["deleted"] == 1
    assert texts(memory.get_all(user_id="ana")) == [render_messages("Ana swam on Tuesdays.")]
    assert memory.delete_all(run_id="never-used") == {
        "message": "Memories deleted successfully!", "deleted": 0, "receipts": []}


def test_delete_all_by_run_leaves_other_namespaces_alone(local, memory):
    other = Memory(local.client, namespace=f"o{uuid.uuid4().hex[:10]}")
    other.add(CAT, user_id="ana", run_id="s1")
    memory.add(BIKE, user_id="ana", run_id="s1")
    assert memory.delete_all(run_id="s1")["deleted"] == 1
    assert len(other.get_all(user_id="ana")["results"]) == 1


def test_separate_memories_agree_on_one_session_connector(local, memory):
    for round_ in range(6):
        user = f"user-{round_}"
        project = memory.project_for(user_id=user, create=True)
        start = threading.Barrier(6)
        added, errors = [], []

        def add():
            try:
                mine = Memory(local.client, namespace=memory.namespace)
                start.wait(timeout=30)
                added.append(mine.add(CAT, user_id=user)["results"][0]["id"])
            except BaseException as error:
                errors.append(error)

        threads = [threading.Thread(target=add) for _ in range(6)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=60)
        assert errors == [] and len(added) == 6 and len(set(added)) == 1
        assert [c["name"] for c in project.connectors()] == [memory.connector_name]
        assert len(memory.get_all(user_id=user)["results"]) == 1


def test_a_session_stored_twice_reads_once_and_is_updated_and_deleted_everywhere(memory):
    [session] = memory.add("The shed padlock code is 4417.", user_id="dave")["results"]
    project = memory.project_for(user_id="dave")
    first = memory.connector_id(project)
    # Two connectors of one name, as concurrent first calls left them before 0.1.28.
    second = project.command("connector.add", kind="jsonl", name=memory.connector_name,
                             config={"acl": {"workspace_readers": True, "credentials": []}})["id"]
    assert second != first
    original = project.read_document(f"connector:{first}:{session['id']}")
    project.import_documents(second, [{key: original[key] for key in ("title", "content", "metadata")}
                                      | {"id": session["id"]}])
    fresh = Memory(memory.client, namespace=memory.namespace)

    assert [item["id"] for item in fresh.get_all(user_id="dave")["results"]] == [session["id"]]
    assert len(fresh.search("shed padlock code", filters={"user_id": "dave"})["results"]) == 1
    assert fresh.add("The shed padlock code is 4417.", user_id="dave")["results"][0]["event"] == "NONE"

    memory.update(session["id"], text="The shed padlock code is 5528.")  # its cache knows one connector
    for connector in (first, second):
        assert "5528" in project.read_document(f"connector:{connector}:{session['id']}")["content"]

    deleted = memory.delete(session["id"])
    assert len(deleted["receipts"]) == 2 and deleted["receipt"] == deleted["receipts"][0]
    assert all(project.verify(r["id"])["verified_local"] for r in deleted["receipts"])
    assert fresh.get_all(user_id="dave") == {"results": []}
    assert fresh.search("shed padlock code", filters={"user_id": "dave"}) == {"results": []}
    assert fresh.get(session["id"]) is None


@pytest.mark.parametrize("edited", ["first", "second"])
def test_copies_that_differ_are_read_as_the_one_edited_last(local, memory, edited):
    long = " ".join(f"Filler {number} about the garden and the weather." for number in range(300))
    turns = [{"role": "user", "content": "The orchard workshop is Monday."}, {"role": "assistant", "content": long},
             {"role": "user", "content": "The orchard workshop needs forty chairs."}]
    [session] = memory.add(turns, user_id="sam")["results"]
    project = memory.project_for(user_id="sam")
    first = memory.connector_id(project)
    original = project.read_document(f"connector:{first}:{session['id']}")
    # Two connectors of one name, as concurrent first calls left them before 0.1.28, and an SDK of
    # that time that edited one copy.
    second = project.command("connector.add", kind="jsonl", name=memory.connector_name,
                             config={"acl": {"workspace_readers": True, "credentials": []}})["id"]
    row = {"id": session["id"], "title": "Conversation", "metadata": original["metadata"]}
    project.import_documents(second, [dict(row, content=original["content"])])
    current = original["content"].replace("Monday", "Friday")
    target, other = (first, second) if edited == "first" else (second, first)
    project.import_documents(target, [dict(row, content=current)])
    project.import_documents(other, [dict(row, content=original["content"])])  # again, unchanged

    grant = local.client.request("POST", f"{local.client._base}/credentials", {"role": "reader", "label": "reader"})
    reading = Client(local.client.url, local.client.workspace, grant["capability"])
    for client in (local.client, reading):
        for order in (["search", "get", "get_all"], ["get_all", "search", "get"], ["get", "get_all", "search"]):
            fresh = Memory(client, namespace=memory.namespace)
            for name in order:
                if name == "get":
                    assert fresh.get(session["id"])["memory"] == current
                elif name == "get_all":
                    assert texts(fresh.get_all(user_id="sam")) == [current]
                else:
                    hits = fresh.search("orchard workshop", user_id="sam")["results"]
                    assert len({hit["hash"] for hit in hits}) == 1 and {hit["id"] for hit in hits} == {session["id"]}
                    assert all(hit["memory"] in current for hit in hits)
                    assert len({hit["byte_start"] for hit in hits}) == len(hits) >= 2  # several excerpts of one text
        assert not any("Monday" in text for text in texts(Memory(client, namespace=memory.namespace).search(
            "Monday", user_id="sam")))
        assert "Monday" not in Memory(client, namespace=memory.namespace).prompt("workshop Monday", user_id="sam")
        ready = Memory(client, namespace=memory.namespace).context("orchard workshop", user_id="sam")
        assert "Friday" in ready["context"] and "Monday" not in ready["context"]
    # Not `memory`: it listed the connectors before the second one was added.
    assert "Friday" in Memory(local.client, namespace=memory.namespace).history(session["id"])[-1]["new_memory"]

    memory.update(session["id"], metadata={"room": "2"})
    for connector in (first, second):
        document = project.read_document(f"connector:{connector}:{session['id']}")
        assert document["content"] == current and document["metadata"]["metadata"] == {"room": "2"}


def test_a_session_only_in_the_second_connector_is_found_by_add(memory):
    [session] = memory.add(BIKE, user_id="gil")["results"]
    project = memory.project_for(user_id="gil")
    first = memory.connector_id(project)
    second = project.command("connector.add", kind="jsonl", name=memory.connector_name,
                             config={"acl": {"workspace_readers": True, "credentials": []}})["id"]
    fresh = Memory(memory.client, namespace=memory.namespace)
    [other] = fresh.add(CAT, user_id="gil")["results"]
    document = project.read_document(f"connector:{first}:{other['id']}")
    project.import_documents(second, [{key: document[key] for key in ("title", "content", "metadata")}
                                      | {"id": other["id"]}])
    project.forget(first, other["id"])
    assert fresh.add(CAT, user_id="gil")["results"][0]["event"] == "NONE"
    assert len(memory.get_all(user_id="gil")["results"]) == 2 and memory.get(session["id"]) is not None


def test_adding_again_with_other_metadata_updates_every_copy(memory):
    [session] = memory.add(BIKE, user_id="ida", metadata={"status": "open"})["results"]
    project = memory.project_for(user_id="ida")
    first = memory.connector_id(project)
    second = project.command("connector.add", kind="jsonl", name=memory.connector_name,
                             config={"acl": {"workspace_readers": True, "credentials": []}})["id"]
    original = project.read_document(f"connector:{first}:{session['id']}")
    project.import_documents(second, [{key: original[key] for key in ("title", "content", "metadata")}
                                      | {"id": session["id"]}])
    fresh = Memory(memory.client, namespace=memory.namespace)
    assert fresh.add(BIKE, user_id="ida", metadata={"status": "closed"})["results"][0]["event"] == "UPDATE"
    assert fresh.get_all(user_id="ida", filters={"status": "open"}) == {"results": []}
    assert fresh.search("teal bike", filters={"user_id": "ida", "status": "open"}) == {"results": []}
    assert len(fresh.search("teal bike", filters={"user_id": "ida", "status": "closed"})["results"]) == 1


def test_a_session_forgotten_in_the_second_connector_stays_forgotten(memory):
    project = memory.project_for(user_id="jo", create=True)
    policy = {"acl": {"workspace_readers": True, "credentials": []}}
    first = project.command("connector.add", kind="jsonl", name=memory.connector_name, config=policy)["id"]
    [session] = memory.add(CAT, user_id="jo")["results"]
    second = project.command("connector.add", kind="jsonl", name=memory.connector_name, config=policy)["id"]
    original = project.read_document(f"connector:{first}:{session['id']}")
    other_id = f"{project.id}.{'0123456789abcdef' * 2}"
    document = {key: original[key] for key in ("title", "content", "metadata")} | {"id": other_id}
    project.import_documents(second, [document])  # only the second connector ever held it
    fresh = Memory(memory.client, namespace=memory.namespace)
    assert len(fresh.delete(other_id)["receipts"]) == 1
    assert project.import_documents(first, [document])["forgotten_skipped"] == 1
    assert fresh.get(other_id) is None


def test_memory_enumeration_ignores_other_connectors_with_memory_shaped_ids(memory):
    [session] = memory.add("I keep this session.", user_id="erin")["results"]
    project = memory.project_for(user_id="erin")
    other = project.connector("unrelated-documents")
    unrelated_id = f"{project.id}.0123456789abcdef0123456789abcdef"
    project.import_documents(other, [{
        "id": unrelated_id,
        "title": "An unrelated source",
        "content": "Keep this document; it is not a Memory session.",
        "metadata": {"user_id": "erin"},
    }])

    assert [item["id"] for item in memory.get_all(user_id="erin")["results"]] == [session["id"]]

    deleted = memory.delete_all(user_id="erin")
    assert deleted["deleted"] == 1
    assert memory.get(session["id"]) is None
    assert project.read_document(f"connector:{other}:{unrelated_id}")["content"] == (
        "Keep this document; it is not a Memory session."
    )


def test_reset_deletes_only_this_namespace(local, memory):
    other = Memory(local.client, namespace=f"o{uuid.uuid4().hex[:10]}")
    other.add(CAT, user_id="hana")
    memory.add(BIKE, user_id="hana")
    memory.add(CAT, user_id="ivan")
    reset = memory.reset()
    assert len(reset["receipts"]) == 2 and all(r["verified_local"] for r in reset["receipts"])
    assert memory.get_all(user_id="hana") == {"results": []}
    assert memory.project_for(user_id="ivan") is None
    assert "Pixel" in texts(other.search("grey cat", filters={"user_id": "hana"}))[0]


def test_bad_capability_raises_permission_error(local):
    bad = Client(local.url, local.session["workspace"], "not-the-capability")
    with pytest.raises(GraphiclePermissionError) as denied:
        bad.project("anything")
    assert isinstance(denied.value, PermissionError) and isinstance(denied.value, GraphicleError)
    assert denied.value.status == 403 and denied.value.message == "Workspace access denied"
    with pytest.raises(PermissionError):
        Memory(bad).search("anything", filters={"user_id": "alice"})
    with pytest.raises(GraphicleError) as rejected:
        local.client.command("no.such.operation")
    assert rejected.value.status == 400 and not isinstance(rejected.value, PermissionError)


def test_the_capability_is_never_sent_over_plain_http_to_another_host():
    with pytest.raises(ValueError, match="loopback"):
        Client("http://memory.example.com:8854", "w", "secret")
    for url in (
        "https://memory.example.com",
        "http://127.0.0.1:1",
        "http://127.0.0.2:1",
        "http://localhost:1",
        "http://[::1]:1",
        "http://[::ffff:127.0.0.1]:1",
    ):
        Client(url, "w", "secret")
    Client("http://10.0.0.5:8854", "w", "secret", insecure_http=True)


def test_memory_facade_argument_shapes_and_unsupported_features(memory):
    with pytest.raises(ValueError, match="at least one of"):
        memory.search("anything")
    with pytest.raises(ValueError, match="at least one of"):
        memory.get_all(filters={"topic": "x"})
    with pytest.raises(ValueError):
        memory.add("hello")  # no scope
    with pytest.raises(ValueError, match="whitespace"):
        memory.add("hello", user_id="two words")
    for unsupported in [{"expiration_date": "soon"}, {"memory_type": "procedural_memory"}, {"prompt": "x"}]:
        with pytest.raises(ValueError):
            memory.add("hello", user_id="u", **unsupported)
    with pytest.raises(ValueError, match="Unsupported filter"):
        memory.search("x", filters={"user_id": "u", "score": {"near": 1}})
    with pytest.raises(TypeError):
        memory.search("x", filters={"user_id": "u"}, colour="red")
    assert memory.history("anything") == []
    assert memory.get("not-a-memory-id") is None
    assert memory.add([{"role": "assistant", "content": None}], user_id="u") == {"results": []}
    rendered = render_messages([{"role": "system", "content": "Be brief."},
                                {"role": "user", "name": "Ana", "content": [{"type": "text", "text": "Hi"}]}],
                               timestamp="2023/05/20 (Sat) 02:21")
    assert rendered == "Conversation date: 2023/05/20 (Sat) 02:21\n\nsystem: Be brief.\n\nuser (Ana): Hi\n\n"


def node_major():
    """The major version of the Node that runs here, or 0 (some machines have a ``node`` that does not run)."""
    try:
        shown = subprocess.run(["node", "--version"], capture_output=True, text=True, timeout=60).stdout
    except (OSError, subprocess.SubprocessError):
        return 0
    major = shown.strip().lstrip("v").split(".")[0]
    return int(major) if major.isdigit() else 0


@pytest.mark.skipif(node_major() < 18, reason="needs Node 18 or newer")
def test_the_typescript_memory_class_passes_its_tests_on_the_service(local):
    environment = {**os.environ, "GRAPHICLE_TEST_URL": local.client.url,
                   "GRAPHICLE_TEST_WORKSPACE": local.client.workspace,
                   "GRAPHICLE_TEST_KEY": local.client._capability}
    done = subprocess.run(["node", "--test", "test/memory.test.js"], cwd=ROOT.parents[1] / "sdk" / "typescript",
                          env=environment, capture_output=True, text=True, timeout=300)
    assert done.returncode == 0, done.stdout[-6000:] + done.stderr[-2000:]


# Function calling and async use -------------------------------------------------------------

def shipped_project(client, key):
    project = client.project(key)
    chats = project.connector("chats")
    project.import_documents(chats, [{"id": "s1", "title": "Kickoff",
                                      "content": "user: We ship the teal release on Friday.\n\nassistant: Noted.\n\n"}])
    return project, chats


def test_tool_schemas_are_the_services_published_mcp_tools(local):
    project = local.client.project(f"tools-{uuid.uuid4().hex[:8]}")
    listed = local.client.request("POST", f"/mcp/{local.client.workspace}/{project.id}",
                                  {"jsonrpc": "2.0", "id": 1, "method": "tools/list"})["result"]["tools"]
    tools = Tools(project)
    readable = [tool for tool in listed if tool["annotations"]["readOnlyHint"]]
    assert tools.definitions() == readable and "recall_project" in tools.names()
    by_name = {tool["name"]: tool for tool in listed}
    for entry in tools.schemas("openai"):
        assert entry["type"] == "function"
        assert entry["function"]["parameters"] == by_name[entry["function"]["name"]]["inputSchema"]
    anthropic = {entry["name"]: entry for entry in tools.schemas("anthropic")}
    assert anthropic["session_timeline"]["input_schema"] == by_name["session_timeline"]["inputSchema"]
    assert [entry["name"] for entry in tools.schemas("openai-responses")] == tools.names()
    assert tool_schemas(project, "anthropic") == tools.schemas("anthropic")
    # This server runs without MCP learning, so no memory write tool is published; the one
    # write tool it publishes is graph_link, which persists cross-repository edges.
    assert "propose_memory" not in by_name and "graph_link" not in tools.names()
    assert sorted(Tools(project, include_write=True).names()) == sorted(tools.names() + ["graph_link"])
    with pytest.raises(ValueError):
        tools.schemas("gemini")


def test_tool_calls_run_through_mcp_and_failures_go_back_to_the_model(local):
    project, chats = shipped_project(local.client, f"calls-{uuid.uuid4().hex[:8]}")
    tools = Tools(project)
    chat = tools.resolve({"id": "call_1", "type": "function", "function": {
        "name": "recall_project", "arguments": json.dumps({"question": "When does the teal release ship?"})}})
    assert chat["role"] == "tool" and chat["tool_call_id"] == "call_1"
    assert "Friday" in json.loads(chat["content"])["evidence"][0]["text"]
    block = tools.resolve({"type": "tool_use", "id": "toolu_1", "name": "read_project_source",
                           "input": {"source_id": f"connector:{chats}:s1"}})
    assert block["type"] == "tool_result" and "is_error" not in block
    assert "teal release" in json.loads(block["content"])["quote"]
    item = tools.resolve({"type": "function_call", "call_id": "fc_1", "name": "repository_files", "arguments": ""})
    assert item["type"] == "function_call_output" and f"connector:{chats}:s1" in item["output"]

    unknown = tools.resolve({"type": "tool_use", "id": "toolu_2", "name": "approve_memory", "input": {}})
    assert unknown["is_error"] is True and "Unknown tool" in unknown["content"]
    invalid = tools.resolve({"type": "tool_use", "id": "toolu_3", "name": "recall_project", "input": {"question": 7}})
    assert invalid["is_error"] is True and "contract" in invalid["content"]  # the service's schema check
    with pytest.raises(ValueError, match="repository_id"):
        tools.call("recall_project", {"question": "anything", "repository_id": "another-project"})
    with pytest.raises(ValueError, match="Unknown tool"):
        tools.call("run_command", {})


def test_tools_of_one_users_project_read_that_project_only(memory):
    # One key reads every user's project, but a model given Tools(project) cannot
    # reach another project unless the application opts in with cross_project=True.
    memory.add(BIKE, user_id="alice")
    memory.add(CAT, user_id="bob")
    alice, bob = memory.project_for(user_id="alice"), memory.project_for(user_id="bob")
    tools = Tools(bob)
    assert "list_projects" not in tools.names()
    for name in ("recall_project", "read_project_source"):
        schema = next(tool for tool in tools.definitions() if tool["name"] == name)["inputSchema"]
        assert "repo" not in schema["properties"]
    for arguments in ({"question": "What color is my bike?", "repo": alice.id},
                      {"question": "What color is my bike?", "scope": "workspace"}):
        with pytest.raises(ValueError, match="this project only"):
            tools.call("recall_project", arguments)
    # Sent anyway, the service refuses both: a project connection reads its own project.
    path = f"/mcp/{bob.client.workspace}/{bob.id}"
    for arguments in ({"question": "bike", "repo": alice.id}, {"question": "bike", "scope": "workspace"}):
        reply = bob.client.request("POST", path, {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                                  "params": {"name": "recall_project", "arguments": arguments}})
        assert "workspace connection" in reply["error"]["message"]
    assert "teal" not in json.dumps(tools.call("recall_project", {"question": "What color is my bike?"}))
    # Opted in: the workspace connection's tools, this project first, another one by repo.
    wide = Tools(bob, cross_project=True)
    assert "list_projects" in wide.names()
    packet = wide.call("recall_project", {"question": "What color is my bike?"})
    assert packet["scope"] == "workspace" and packet["projects"][0]["repository_id"] == bob.id
    named = wide.call("recall_project", {"question": "What color is my bike?", "repo": alice.id})
    assert named["repository_id"] == alice.id and "teal" in json.dumps(named["evidence"])


def test_memory_prompt_quotes_only_the_scope_s_excerpts(memory):
    memory.add(BIKE, user_id="alice")
    prompt = memory.prompt("What color is my bike?", user_id="alice")
    assert "[1] connector:" in prompt and "teal with a brass bell" in prompt
    assert "No stored excerpt matched" in memory.prompt("What color is my bike?", user_id="bob")
    assert memory.prompt("bike", filters={"user_id": "alice"}, instructions="Use these.").startswith("Use these.")


def test_one_call_gives_a_ready_context(memory):
    memory.add([{"role": "user", "content": "Always answer in French, please."},
                {"role": "assistant", "content": "D'accord."}], user_id="vera", timestamp="2024-04-01")
    memory.add(BIKE, user_id="vera", timestamp="2024-05-01")
    memory.add("The bike code is OLD-1.", user_id="vera", expiration_date="2020-01-01")
    ready = memory.context("What color is my bike?", user_id="vera", max_tokens=2000)
    assert "teal" in ready["context"] and "OLD-1" not in ready["context"]
    # A standing instruction is there although the question shares no word with it.
    assert "answer in French" in ready["context"]
    assert any("French" in item["text"] for item in ready["composition"]["standing"]), ready["composition"]
    assert ready["composition"]["tokens"] <= 2000
    plain = memory.context("What color is my bike?", user_id="vera", compose=False)
    assert "teal" in plain["context"] and "French" not in plain["context"]
    assert memory.context("bike", user_id="nobody") == {"context": "", "composition": None}


def test_async_client_runs_the_same_calls_in_worker_threads(local):
    async def scenario():
        client = AsyncClient(local.client.url, local.client.workspace, local.client._capability)
        project = await client.project(f"async-{uuid.uuid4().hex[:8]}")
        assert isinstance(project, AsyncProject) and project.id == project.sync.id
        chats = await project.connector("chats")
        await project.import_documents(chats, [{"id": "a1", "title": "Plan",
                                                "content": "user: The amber launch moved to May.\n\n"}])
        packets = await asyncio.gather(*(project.context("When is the amber launch?") for _ in range(3)))
        assert all("May" in packet["evidence"][0]["text"] for packet in packets)
        schemas = await AsyncTools(project).schemas("anthropic")
        assert any(entry["name"] == "recall_project" for entry in schemas)
        memory = AsyncMemory(client, namespace=f"t{uuid.uuid4().hex[:10]}")
        await memory.add(CAT, user_id="carol")
        assert "Pixel" in await memory.prompt("What is my cat called?", user_id="carol")
        receipt = await project.forget(chats, ["a1"])
        assert (await project.verify(receipt["id"]))["verified_local"] is True

    asyncio.run(scenario())
