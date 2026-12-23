#!/usr/bin/env python3
"""Time of one memory call as the number of stored sessions grows.

Synthetic sessions (made here from a fixed seed) are stored for one user
through the Python SDK and a real `graphicle serve`; at each size the tool
times single calls against that store: storing one more session, reading one,
its versions, listing twenty, one search and one certified deletion. With
`--observe`, a job of model calls runs against a stub on this machine, whose
replies cost nothing, so its time a call is the service's own work. No model
is called and nothing measures answers.

    python3 tools/session_scale.py --binary /abs/graphicle \\
      --sizes 500,1000,2000,4000 --observe --out runs/scale.json
"""
import argparse
import hashlib
import http.server
import json
import random
import statistics
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / 'sdk' / 'python'))

from graphicle_sdk import LocalServer, Memory  # noqa: E402

SEED = 20261223
WORDS = ('garden kitchen invoice train flight museum violin recipe cable window engine harbour lesson ticket '
         'market bridge printer blanket compass lantern orchard passport saddle teapot umbrella walnut').split()


def session(number, turns=24):
    """One conversation of about 4 KB; the same number gives the same text."""
    pick = random.Random(SEED * 1000003 + number)
    out = []
    for turn in range(turns):
        words = ' '.join(pick.choice(WORDS) for _ in range(22))
        out.append({'role': 'user' if turn % 2 == 0 else 'assistant',
                    'content': f'Session {number}, turn {turn}: {words}.'})
    return out


class Stub(http.server.BaseHTTPRequestHandler):
    """A model that answers every request with one note quoting nothing."""

    def do_POST(self):
        self.rfile.read(int(self.headers.get('content-length', 0)))
        body = json.dumps({'id': 'stub', 'model': 'stub', 'choices': [
            {'index': 0, 'finish_reason': 'stop', 'message': {'role': 'assistant', 'content': '{"notes":[]}'}}],
            'usage': {'prompt_tokens': 1, 'completion_tokens': 1, 'total_tokens': 2}}).encode()
        self.send_response(200)
        self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def timed(call, repeats):
    """Median and largest of `repeats` calls, in milliseconds; `call` gets the repeat's number."""
    spent = []
    for number in range(repeats):
        started = time.perf_counter()
        call(number)
        spent.append((time.perf_counter() - started) * 1000)
    return {'median_ms': round(statistics.median(spent), 2), 'max_ms': round(max(spent), 2), 'calls': repeats}


def measure(memory, stored, repeats, fresh, observe):
    user = {'user_id': 'scale'}
    project = memory.project_for(**user)
    connector = memory.connector_id(project)
    ids = random.Random(SEED + len(stored)).sample(stored, repeats)
    added = []

    def add(number):
        result = memory.add(session(fresh + number), **user)['results']
        assert result[0]['event'] == 'ADD', result
        added.append(result[0]['id'])

    row = {'add': timed(add, repeats),
           'get': timed(lambda i: memory.get(ids[i]) or sys.exit('a stored session was not found'), repeats),
           'versions': timed(lambda i: project.versions(connector, ids[i]), repeats),
           'get_all_20': timed(lambda i: memory.get_all(filters=user, top_k=20), 3),
           'search': timed(lambda i: memory.search(f'Session {i} garden harbour lesson', filters=user, top_k=5), 5),
           'delete': timed(lambda i: memory.delete(added[i]), repeats)}
    if observe:
        started = time.perf_counter()
        queued = project.enqueue('observer_notes', include=[f'connector:{connector}:'], max_calls=16,
                                 max_input_tokens=512000, max_output_tokens=64000)
        job = project.wait(queued['id'], 1800, interval=0.05)
        assert job['state'] == 'complete', job.get('error')
        calls = job['result']['units']['processed_now']
        row['observe_per_call'] = {'median_ms': round((time.perf_counter() - started) * 1000 / max(1, calls), 2),
                                   'calls': calls}
    return row


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--binary', type=Path, required=True)
    p.add_argument('--sizes', default='500,1000,2000,4000')
    p.add_argument('--repeats', type=int, default=9)
    p.add_argument('--observe', action='store_true', help='also time an observer job against a stub model')
    p.add_argument('--out', type=Path, required=True)
    a = p.parse_args()
    sizes = [int(size) for size in a.sizes.split(',')]
    if sizes != sorted(set(sizes)) or sizes[0] < a.repeats or a.repeats < 1:
        p.error('--sizes must grow, and each hold at least --repeats sessions')
    stub = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Stub)
    threading.Thread(target=stub.serve_forever, daemon=True).start()
    with a.binary.open('rb') as program:
        report = {'binary_sha256': hashlib.file_digest(program, 'sha256').hexdigest(), 'seed': SEED, 'sizes': {}}
    with tempfile.TemporaryDirectory() as folder:
        config = Path(folder) / 'models.json'
        config.write_text(json.dumps({'default_model': 'stub', 'models': {'stub': {
            'protocol': 'chat', 'base_url': f'http://127.0.0.1:{stub.server_address[1]}/v1', 'model': 'stub',
            'input_limit': 32000, 'output_limit': 4000}}}))
        with LocalServer(a.binary, Path(folder) / 'data', config, timeout=600) as client:
            memory = Memory(client)
            stored, fresh = [], 10_000_000
            for size in sizes:
                while len(stored) < size:
                    stored.append(memory.add(session(len(stored)), user_id='scale')['results'][0]['id'])
                report['sizes'][size] = measure(memory, stored, a.repeats, fresh, a.observe)
                fresh += a.repeats
                print(size, json.dumps(report['sizes'][size]), flush=True)
                a.out.parent.mkdir(parents=True, exist_ok=True)
                a.out.write_text(json.dumps(report, indent=2) + '\n')
    stub.shutdown()


if __name__ == '__main__':
    main()
