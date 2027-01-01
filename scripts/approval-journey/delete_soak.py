"""Exercise real WS dispatch, provider processes and SQLite across repeated live family deletions."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
from pathlib import Path
import random
import sqlite3
import tempfile
import time

import psutil
from websockets.sync.client import connect

from run import ROOT, request, running_server


def verify_ready(db, home, family, timeout=40):
    deadline = time.monotonic() + timeout
    while True:
        children = [row[0] for row in db.execute(
            "SELECT child_thread_id FROM orchestration_v2_projection_subagents "
            "WHERE thread_id=? AND origin='app_owned' ORDER BY child_thread_id", [family])]
        requests = db.execute(
            "SELECT thread_id,kind FROM orchestration_v2_projection_runtime_requests "
            "WHERE status='pending' AND thread_id IN (SELECT value FROM json_each(?))",
            [json.dumps([family, *children])]).fetchall()
        if len(set(children)) == 2 and len({r[0] for r in requests}) == 3:
            assert sorted(kind for _, kind in requests) == ["command", "user_input", "user_input"], requests
            workers = [psutil.Process(int((home / f"{family}-{role}").read_text("utf8")))
                       for role in ("parent", "0", "2")]
            assert len({p.pid for p in workers}) == 3
            return children, workers
        if time.monotonic() >= deadline:
            raise TimeoutError((family, children, requests))
        time.sleep(0.025)


def exercise(origin, token, pid, home, workspace, rounds, concurrency):
    url = f"ws://{origin}/ws?orchestrationProtocol=2"
    def connection():
        return connect(url, additional_headers={"Authorization": f"Bearer {token}"},
                       proxy=None, open_timeout=8, close_timeout=3)
    project = "delete-soak"
    with connection() as ws:
        request(ws, "projects.mutate", type="project.create", commandId="project", projectId=project,
            title="Concurrent delete", workspaceRoot=str(workspace))
    server = psutil.Process(pid)
    db_uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"

    def cycle(n):
        family = f"FAMILY_{n}"
        with connection() as ws:
            request(ws, "orchestration.dispatchCommand", type="thread.create", commandId=f"create-{n}",
                threadId=family, title=family, projectId=project, providerInstanceId="codex",
                runtimeMode="approval-required", interactionMode="default",
                modelSelection=dict(instanceId="codex", model="gpt-6-astra"))
            request(ws, "orchestration.dispatchCommand", type="message.dispatch", commandId=f"start-{n}",
                threadId=family, messageId=f"message-{n}", text=family, createdBy="user",
                creationSource="web", attachments=[], dispatchMode=dict(type="start_immediately"))
        with closing(sqlite3.connect(db_uri, uri=True, timeout=5)) as db:
            children, workers = verify_ready(db, home, family)
            assert all(server in worker.parents() for worker in workers)
            time.sleep(random.Random(n).uniform(0, 0.06))
            with connection() as ws:
                start = time.monotonic()
                request(ws, "orchestration.dispatchCommand", type="thread.delete", commandId=f"delete-{n}",
                    threadId=family, delegatedThreadIds=children)
            _, alive = psutil.wait_procs(workers, timeout=8)
            elapsed = (time.monotonic() - start) * 1000
            assert not alive, (family, alive)
            ids = json.dumps([family, *children])
            for table in ("projection_threads", "projection_runs", "projection_runtime_requests"):
                assert db.execute(f"SELECT count(*) FROM orchestration_v2_{table} WHERE thread_id IN "
                                  "(SELECT value FROM json_each(?))", [ids]).fetchone() == (0,), table
            assert db.execute("SELECT count(*) FROM orchestration_v2_deleted_thread_ids WHERE thread_id IN "
                              "(SELECT value FROM json_each(?))", [ids]).fetchone() == (3,)
        return elapsed

    times = []
    with ThreadPoolExecutor(concurrency) as pool:
        for first in range(0, rounds, concurrency):
            times.extend(pool.map(cycle, range(first, min(rounds, first + concurrency))))
            if len(times) % 10 == 0 or len(times) == rounds:
                print("rounds", len(times), "handles", server.num_handles(),
                      "private", server.memory_info().private, "last_ms", round(times[-1]), flush=True)
    with closing(sqlite3.connect(db_uri, uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert db.execute("SELECT count(*) FROM orchestration_v2_projection_threads").fetchone() == (0,)
        assert db.execute("SELECT count(*) FROM orchestration_v2_deleted_thread_ids").fetchone() == (rounds * 3,)
    with connection() as ws:
        request(ws, "projects.mutate", type="project.delete", commandId="delete-project", projectId=project)
    print("families", rounds, "processes", rounds * 3, "p95_ms", round(sorted(times)[int(.95 * (rounds-1))]),
          "max_ms", round(max(times)), "project removed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--rounds", type=int, default=100)
    parser.add_argument("--concurrency", type=int, default=2)
    args = parser.parse_args()
    if not __debug__ or args.rounds < 1 or not 1 <= args.concurrency <= 4:
        parser.error("Assertions, positive rounds and 1-4 concurrent families required")
    (ROOT / ".tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / ".tmp", prefix="live-delete-") as tmp:
        home, workspace = Path(tmp)/"home", Path(tmp)/"repo"
        home.mkdir()
        workspace.mkdir()
        with running_server(args.server.resolve(strict=True), ROOT/"apps/web/dist", "delete-soak", home) as server:
            exercise(*server[:3], home, workspace, args.rounds, args.concurrency)
        server_log = (home/"server.log").read_text("utf8", errors="replace")
        assert "panicked at" not in server_log and "SQLITE_BUSY" not in server_log
