#!/usr/bin/env python3
"""How often the first results of a question hold an outdated fact.

A user moves house, and both addresses stay in memory. A reader that is given
the old one first, or only the old one, answers wrongly however well it reads.
This scores the saved packets of a `retrieval_recall.py` run on questions whose
fact changed: LongMemEval's `knowledge-update` type, whose labels name the
sessions that state the fact and whose dates order them. The newest labelled
session holds the current value; the older ones hold outdated values. No model
is called, nothing is judged, and labels are read for scoring only.

    python3 tools/outdated_facts.py --run runs/lme-s \\
      --dataset /abs/longmemeval_s_cleaned.json --paired basic-8k,basic-8k-dated

Per variant and depth k (the first k excerpts, in the packet's order):
  current           share of questions whose current session is among them
  outdated_only     share with an outdated session and not the current one
  outdated_before   share where an outdated session comes before the current
                    one, or without it
  neither           share with no labelled session
Each with a 95% bootstrap interval over questions. A question that asks for
the earlier value itself ("what was my previous address") is scored apart
(`asks_past`): there the older session is the right one. A question whose
labelled sessions share one date, or number fewer than two, has no order and
is counted as `unordered`, never scored.
"""
import argparse
import json
import random
import re
import statistics
import sys
from datetime import datetime
from pathlib import Path

from qualify_longmemeval import history

DEPTHS = (1, 3, 5, 10, 40)
PAST = re.compile(r'\b(?:previous(?:ly)?|former(?:ly)?|original(?:ly)?|initial(?:ly)?|used to|at first|'
                  r'before (?:i|my|the)|old(?:er)?)\b', re.I)
MEASURES = ('current', 'outdated_only', 'outdated_before', 'neither')


def when(text):
    """A session's date and time; None when it is not LongMemEval's form."""
    try:
        return datetime.strptime(re.sub(r'\s*\([A-Za-z]{3}\)\s*', ' ', text).strip(), '%Y/%m/%d %H:%M')
    except ValueError:
        return None


def versions(dates, labelled):
    """(current, outdated): the newest labelled session and the older ones, or None without an order.
    `dates` maps a session to its date text."""
    times = {session: when(dates.get(session, '')) for session in set(labelled)}
    if len(times) < 2 or None in times.values():
        return None
    newest = max(times.values())
    current = {session for session, time in times.items() if time == newest}
    outdated = set(times) - current
    return (current, outdated) if outdated else None


def score(order, current, outdated, depths=DEPTHS):
    """Measures of one question; `order` is the session of each excerpt, best first."""
    row = {}
    for k in depths:
        head = order[:k]
        first = {name: next((i for i, session in enumerate(head) if session in group), None)
                 for name, group in (('current', current), ('outdated', outdated))}
        now, old = first['current'], first['outdated']
        row[k] = {'current': now is not None, 'outdated_only': old is not None and now is None,
                  'outdated_before': old is not None and (now is None or old < now),
                  'neither': old is None and now is None}
    return row


def interval(values, seed=7, resamples=2000):
    """Mean and the 95% bootstrap interval of it."""
    if not values:
        return None
    rng = random.Random(seed)
    means = sorted(statistics.fmean(rng.choices(values, k=len(values))) for _ in range(resamples))
    return {'mean': round(statistics.fmean(values), 4),
            'ci95': [round(means[int(0.025 * resamples)], 4), round(means[int(0.975 * resamples) - 1], 4)]}


def table(rows, depths=DEPTHS):
    return {str(k): {name: interval([float(row[k][name]) for row in rows]) for name in MEASURES} for k in depths}


def session_names(row, stable):
    """The run's name of each session file (`file:<name>`) and the session it holds."""
    if stable:
        from retrieval_recall import stable_history
        return stable_history(row)[2]
    return history(row)[2]


def evaluate(run, dataset, variants, pairs, kinds):
    protocol = json.loads((run / 'PROTOCOL.json').read_text())['inputs']
    selected = {question['id'] for question in protocol['questions']}
    stable = 'session_names' in protocol
    scored = {variant: {} for variant in variants}
    past, unordered, missing = set(), 0, []
    for row in dataset:
        if row['question_id'] not in selected or row['question_type'] not in kinds or row['question_id'].endswith('_abs'):
            continue
        dates = dict(zip(row['haystack_session_ids'], row['haystack_dates'], strict=True))
        order = versions(dates, row['answer_session_ids'])
        if order is None:
            unordered += 1
            continue
        if PAST.search(row['question']):
            past.add(row['question_id'])
        names = session_names(row, stable)
        for variant in variants:
            saved = run / 'cases' / row['question_id'] / f'{variant}.packet.json'
            if not saved.exists():
                missing.append([row['question_id'], variant])
                continue
            packet = json.loads(saved.read_text())
            sessions = [names.get(window.get('id')) for window in packet.get('evidence') or []]
            scored[variant][row['question_id']] = score(sessions, *order)
    report = {'contract': 'graphicle.outdated-facts.v1', 'types': sorted(kinds), 'model_calls': 0,
              'dataset_sha256': protocol['dataset_sha256'], 'binary_sha256': protocol['binary_sha256'],
              'unordered': unordered, 'missing_packets': missing, 'variants': {}, 'paired': []}
    for variant, rows in scored.items():
        now = [row for question, row in rows.items() if question not in past]
        then = [row for question, row in rows.items() if question in past]
        report['variants'][variant] = {'n': len(now), 'depths': table(now), 'asks_past': {'n': len(then), 'depths': table(then)}}
    for a, b in pairs:
        both = [question for question in scored[a] if question in scored[b] and question not in past]
        report['paired'].append({'pair': [a, b], 'n': len(both), 'difference': {str(k): {
            name: interval([float(scored[b][q][k][name]) - float(scored[a][q][k][name]) for q in both])
            for name in MEASURES} for k in DEPTHS}})
    return report


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--run', type=Path, required=True, help='the --out folder of a retrieval_recall.py run')
    p.add_argument('--dataset', type=Path, required=True)
    p.add_argument('--variants', help='default: every variant of the run')
    p.add_argument('--types', default='knowledge-update', help='question types whose fact changed')
    p.add_argument('--paired', action='append', default=[], help='A,B: the difference B - A over the same questions')
    p.add_argument('--out', type=Path, help='default: OUTDATED.json in the run folder')
    a = p.parse_args()
    protocol = json.loads((a.run / 'PROTOCOL.json').read_text())['inputs']
    import hashlib
    with a.dataset.open('rb') as source:
        if hashlib.file_digest(source, 'sha256').hexdigest() != protocol['dataset_sha256']:
            p.error('this is not the dataset the run froze')
    variants = a.variants.split(',') if a.variants else list(protocol['variants'])
    pairs = [tuple(pair.split(',')) for pair in a.paired]
    if set(variants) - set(protocol['variants']) or any(len(x) != 2 or not set(x) <= set(variants) for x in pairs):
        p.error('--variants and --paired name variants of the run')
    report = evaluate(a.run, json.loads(a.dataset.read_text()), variants, pairs, set(a.types.split(',')))
    (a.out or a.run / 'OUTDATED.json').write_text(json.dumps(report, indent=2) + '\n')
    for variant, found in report['variants'].items():
        print(variant, 'n', found['n'], json.dumps({k: v for k, v in found['depths'].items() if k in ('1', '5')}))
    for pair in report['paired']:
        print('paired', json.dumps({'pair': pair['pair'], 'n': pair['n'], '5': pair['difference']['5']}))
    return 1 if report['missing_packets'] else 0


if __name__ == '__main__':
    sys.exit(main())
