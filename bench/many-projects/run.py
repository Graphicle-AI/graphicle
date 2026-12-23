#!/usr/bin/env python3
"""Measure one server with many projects on PostgreSQL: memory and time of the
server and of the process that links imports. README.md says what each stage
does. Standard library only; Linux (it reads /proc and the children's peak RSS).
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import time
from pathlib import Path

import generate

PAST = "2000-01-01T00:00:00.000000Z"


class Run:
    def __init__(self, args: argparse.Namespace):
        self.args = args
        self.out: Path = args.out
        self.out.mkdir(parents=True, exist_ok=True)
        self.source: Path = args.work / "source"
        self.env = {**os.environ, "GRAPHICLE_DATABASE_URL": args.database_url, "GRAPHICLE_PHASE_TIMINGS": "1",
                    "GRAPHICLE_NO_UPDATE_NOTIFIER": "1", "HOME": str(args.work / "home")}
        (args.work / "home").mkdir(parents=True, exist_ok=True)
        self.result: dict = {"label": args.label}
        self.started = time.time()

    def save(self, stage: str, value: dict) -> None:
        value["at_seconds"] = round(time.time() - self.started, 1)
        self.result[stage] = value
        (self.out / f"{self.args.label}.json").write_text(json.dumps(self.result, indent=2) + "\n")
        print(stage, json.dumps(value), flush=True)

    def command(self, data: Path, *arguments: str) -> list[str]:
        return [str(self.args.bin), "--data-dir", str(data), *arguments]

    def spawn(self, log: str, command: list[str]) -> subprocess.Popen:
        handle = open(self.out / f"{self.args.label}.{log}.log", "ab")
        return subprocess.Popen(command, env=self.env, stdin=subprocess.DEVNULL, stdout=handle, stderr=handle)

    def child(self, log: str, command: list[str]) -> dict:
        """Run to the end: exit code, seconds and peak resident memory."""
        began = time.time()
        process = self.spawn(log, command)
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
        return {"exit": process.returncode, "seconds": round(time.time() - began, 2), "peak_mib": round(usage.ru_maxrss / 1024)}

    def sql(self, data: Path, query: str) -> list[list[str]]:
        schema = json.loads((data / "postgres.json").read_text())["schema"]
        text = subprocess.run(
            [self.args.psql, self.args.database_url, "-qtAX", "-F", "\t", "-v", "ON_ERROR_STOP=1",
             "-c", f'SET search_path TO "{schema}"', "-c", query],
            check=True, capture_output=True, text=True).stdout
        return [line.split("\t") for line in text.splitlines() if line]

    def one(self, data: Path, query: str) -> int:
        return int(self.sql(data, query)[0][0])

    # -- stages ----------------------------------------------------------

    def fill(self, data: Path) -> dict:
        began = time.time()
        failed = 0
        for project in range(self.args.projects):
            done = self.child("sync", self.command(data, "sync", str(self.source / generate.name(project)), "--no-graph", "--json"))
            failed += done["exit"] != 0
        return {"seconds": round(time.time() - began, 1), "failed": failed}

    def drain(self, data: Path, processes: dict[str, subprocess.Popen]) -> dict:
        """Until no project or link job is left: when each kind was done, and
        each process's peak resident memory."""
        began = time.time()
        done: dict = {}
        while True:
            left = dict(self.sql(data, "SELECT kind,count(*) FROM am_jobs WHERE kind IN ('project','link') AND state IN ('queued','retry','running') GROUP BY kind"))
            # The link job is queued by the first projection that ends.
            if "project" not in left:
                done.setdefault("project", round(time.time() - began, 1))
            if not left:
                done["link"] = round(time.time() - began, 1)
            if not left:
                break
            exited = [name for name, process in processes.items() if process.poll() is not None]
            if exited or time.time() - began > self.args.limit:
                done["stopped"] = f"exited: {exited}" if exited else f"not done after {self.args.limit} s: {left}"
                break
            time.sleep(1)
        memory = {}
        for name, process in processes.items():
            try:
                status = Path(f"/proc/{process.pid}/status").read_text()
                fields = dict(line.split(":", 1) for line in status.splitlines() if ":" in line)
                memory[name] = {"peak_mib": int(fields["VmHWM"].split()[0]) // 1024, "resident_mib": int(fields["VmRSS"].split()[0]) // 1024}
            except (OSError, KeyError):
                memory[name] = {"exit": process.poll()}
        return {"done_seconds": done, "memory": memory, "jobs": self.jobs(data)}

    def jobs(self, data: Path) -> list[list[str]]:
        return self.sql(data, "SELECT kind,state,count(*),max(attempt),max(coalesce(error,'')) FROM am_jobs WHERE kind IN ('project','link') GROUP BY kind,state ORDER BY kind,state")

    def counts(self, data: Path) -> dict:
        live = "valid_to_episode IS NULL"
        return {
            "nodes": self.one(data, "SELECT count(*) FROM gf_nodes WHERE valid_to_episode IS NULL"),
            "links": self.one(data, f"SELECT count(*) FROM gf_cross_edges WHERE {live}"),
            "unresolved": self.one(data, f"SELECT count(*) FROM gf_cross_unresolved WHERE {live}"),
            "closed": self.one(data, "SELECT (SELECT count(*) FROM gf_cross_edges WHERE valid_to_episode IS NOT NULL)+(SELECT count(*) FROM gf_cross_unresolved WHERE valid_to_episode IS NOT NULL)"),
            "document_links": self.one(data, "SELECT count(*) FROM gf_doc_links"),
        }

    def stop(self, *processes: subprocess.Popen) -> None:
        for process in processes:
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
        for process in processes:
            try:
                process.wait(30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()

    def forget_links(self, data: Path) -> None:
        self.sql(data, "DELETE FROM gf_cross_edges; DELETE FROM gf_cross_unresolved; DELETE FROM gf_cross_packages; DELETE FROM gf_cross_link_state; DELETE FROM gf_doc_links; DELETE FROM gf_doc_link_sources; DELETE FROM gf_doc_link_checkpoints; DELETE FROM gf_doc_link_state")
        self.sql(data, f"UPDATE am_jobs SET state='queued',attempt=0,not_before='{PAST}' WHERE id=(SELECT id FROM am_jobs WHERE kind='link' ORDER BY updated_at DESC LIMIT 1)")

    def link_result(self, data: Path) -> dict:
        text = self.sql(data, "SELECT coalesce(result,'{}') FROM am_jobs WHERE kind='link' ORDER BY updated_at DESC LIMIT 1")
        found = json.loads(text[0][0]) if text else {}
        return {"relinked": len(found.get("relinked") or []), "reused": len(found.get("reused") or [])}

    def repeat(self, stage: str, once) -> None:
        """`once(n)` `--repeats` times; every result is saved as it comes."""
        for n in range(1, self.args.repeats + 1):
            self.save(f"{stage}_{n}", once(n))

    def change(self, data: Path, stage: str, project: int, edit) -> dict:
        path = self.source / generate.name(project) / generate.name(project) / "m000.py"
        path.write_text(edit(path.read_text()))
        value = {"sync": self.child("sync", self.command(data, "sync", str(self.source / generate.name(project)), "--no-graph", "--json"))}
        value["project_job"] = self.child(stage, self.command(data, "worker", "--once"))
        value["link_job"] = self.child(stage, self.command(data, "worker", "--once"))
        value.update(self.link_result(data))
        value["jobs"] = self.jobs(data)
        value["counts"] = self.counts(data)
        return value

    def all(self) -> None:
        args = self.args
        modules = generate.write(self.source, args.projects, args.nodes, not args.own_names_only)
        data = args.work / "data"
        self.save("fill", {"projects": args.projects, "modules_each": modules, **self.fill(data)})

        # One server that does everything, as `serve` does by default.
        server = self.spawn("serve", self.command(data, "serve", "--port", "0"))
        value = self.drain(data, {"server": server})
        self.stop(server)
        self.save("serve_alone", {**value, "counts": self.counts(data)})

        # The link job alone, from nothing, in a process of its own.
        def first(_: int) -> dict:
            self.forget_links(data)
            return {**self.child("first_link", self.command(data, "worker", "--once")),
                    **self.link_result(data), "jobs": self.jobs(data), "counts": self.counts(data)}

        def remark(n: int):
            return lambda text: f"# Remark {n}.\n" + text

        self.repeat("first_link", first)
        self.repeat("comment", lambda n: self.change(data, "comment", 0, remark(n)))
        self.repeat("export", lambda n: self.change(data, "export", 0, lambda text: text + f"\n\ndef added{n}(value):\n    return value\n"))
        self.repeat("leaf", lambda n: self.change(data, "leaf", args.projects - 1, remark(n)))

        # A sync of another project while the workspace is being linked.
        self.forget_links(data)
        other = self.source / generate.name(args.projects // 2)
        page = other / "docs" / "page0.md"
        page.write_text(page.read_text() + "\nOne more line.\n")
        worker = self.spawn("second_sync", self.command(data, "worker", "--once"))
        time.sleep(3)
        done = self.child("second_sync", self.command(data, "sync", str(other), "--json"))
        _, status, usage = os.wait4(worker.pid, 0)
        worker.returncode = os.waitstatus_to_exitcode(status)
        self.save("second_sync", {"sync": done, "linking_exit": worker.returncode, "jobs": self.jobs(data)})

        # The server leaves the graph jobs to `graphicle worker`.
        helped = subprocess.run([str(args.bin), "serve", "--help"], capture_output=True, text=True, env=self.env).stdout
        if "--jobs" in helped:
            data = args.work / "data-split"
            self.save("fill_split", self.fill(data))
            server = self.spawn("serve_split", self.command(data, "serve", "--port", "0", "--jobs", "no-graph"))
            worker = self.spawn("worker_split", self.command(data, "worker"))
            value = self.drain(data, {"server": server, "worker": worker})
            self.stop(server, worker)
            self.save("serve_and_worker", {**value, "counts": self.counts(data)})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True, help="an empty folder for the projects and stores")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--database-url", required=True, help="a libpq connection string")
    parser.add_argument("--psql", default="psql")
    parser.add_argument("--projects", type=int, default=45)
    parser.add_argument("--nodes", type=int, default=730_000)
    parser.add_argument("--repeats", type=int, default=3, help="runs of each stage in a process of its own")
    parser.add_argument("--own-names-only", action="store_true", help="pages name no other project's functions")
    parser.add_argument("--limit", type=int, default=2400, help="seconds a stage may take")
    Run(parser.parse_args()).all()
