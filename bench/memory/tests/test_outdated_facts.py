"""tools/outdated_facts.py on a made-up run: no binary and no model."""
import hashlib
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))

import outdated_facts as tool  # noqa: E402


def test_the_newest_labelled_session_is_the_current_one():
    dates = {"a": "2024/05/20 (Mon) 09:00", "b": "2024/05/20 (Mon) 21:00", "c": "2023/12/31 (Sun) 23:59",
             "d": "2024/05/20 (Mon) 21:00", "e": "soon"}
    assert tool.versions(dates, ["a", "b", "c"]) == ({"b"}, {"a", "c"})
    assert tool.versions(dates, ["b", "d", "a"]) == ({"b", "d"}, {"a"})
    for unordered in (["a"], ["b", "d"], ["a", "e"], ["a", "absent"], []):
        assert tool.versions(dates, unordered) is None


def test_measures_follow_the_order_of_the_results():
    current, outdated = {"new"}, {"old", "older"}
    row = tool.score(["x", "old", "new", "older"], current, outdated, (1, 2, 3))
    assert row[1] == {"current": False, "outdated_only": False, "outdated_before": False, "neither": True}
    assert row[2] == {"current": False, "outdated_only": True, "outdated_before": True, "neither": False}
    assert row[3] == {"current": True, "outdated_only": False, "outdated_before": True, "neither": False}
    first = tool.score(["new", "old"], current, outdated, (5,))[5]
    assert first == {"current": True, "outdated_only": False, "outdated_before": False, "neither": False}
    assert tool.score([], current, outdated, (5,))[5]["neither"]


def question(qid, text, kind="knowledge-update"):
    turns = lambda words: [{"role": "user", "content": words, "has_answer": True}]
    return {"question_id": qid, "question_type": kind, "question": text, "answer": "x",
            "question_date": "2024/06/01 (Sat) 10:00", "answer_session_ids": ["old", "new"],
            "haystack_session_ids": ["new", "filler", "old"],
            "haystack_dates": ["2024/05/20 (Mon) 09:00", "2024/05/01 (Wed) 09:00", "2024/04/02 (Tue) 09:00"],
            "haystack_sessions": [turns("I moved to Porto."), turns("Tomatoes."), turns("I live in Lisbon.")]}


def test_a_run_is_scored_by_variant_and_paired(tmp_path):
    data = [question("q1", "Where do I live?"), question("q2", "Where do I live now?"),
            question("q3", "Where did I live previously?"), question("q4", "Where?", "multi-session"),
            question("q5_abs", "Where do I live?")]
    dataset = tmp_path / "data.json"
    dataset.write_text(json.dumps(data))
    run = tmp_path / "run"
    # Sessions are named by their place in the history: 0 new, 1 filler, 2 old.
    orders = {"q1": {"a": [2, 0], "b": [0, 2]}, "q2": {"a": [2, 1], "b": [0]}, "q3": {"a": [2], "b": [2]}}
    for qid, variants in orders.items():
        (run / "cases" / qid).mkdir(parents=True)
        for variant, places in variants.items():
            (run / "cases" / qid / f"{variant}.packet.json").write_text(json.dumps(
                {"evidence": [{"id": f"file:session-{i:04d}.txt", "text": "t"} for i in places]}))
    (run / "PROTOCOL.json").write_text(json.dumps({"inputs": {
        "questions": [{"id": row["question_id"]} for row in data], "variants": {"a": {}, "b": {}},
        "binary_sha256": "x", "dataset_sha256": hashlib.sha256(dataset.read_bytes()).hexdigest()}}))
    proc = subprocess.run([sys.executable, str(ROOT / "tools/outdated_facts.py"), "--run", str(run), "--dataset",
                           str(dataset), "--paired", "a,b"], capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stderr
    report = json.loads((run / "OUTDATED.json").read_text())
    a, b = report["variants"]["a"], report["variants"]["b"]
    assert a["n"] == b["n"] == 2 and a["asks_past"]["n"] == 1 and report["unordered"] == 0
    assert a["depths"]["5"]["outdated_before"]["mean"] == 1.0
    assert a["depths"]["5"]["outdated_only"]["mean"] == 0.5
    assert b["depths"]["1"]["current"] == {"mean": 1.0, "ci95": [1.0, 1.0]}
    assert report["paired"][0]["difference"]["1"]["current"]["mean"] == 1.0
    # Another file than the one the run froze is refused.
    dataset.write_text(json.dumps(data[:1]))
    again = subprocess.run([sys.executable, str(ROOT / "tools/outdated_facts.py"), "--run", str(run), "--dataset",
                            str(dataset)], capture_output=True, text=True, timeout=120)
    assert again.returncode != 0 and "froze" in again.stderr
