"""Real browser wakeups through a half-open TCP connection, optionally under deletion load.

python -B scripts/approval-journey/wake_storm.py target/release/coop-server.exe --delete-rounds 100

Uses the same isolated --home-dir runner, Chromium and Python packages as the approval
and deletion journeys. The first phase includes a real 31-second background dwell.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
import time

import psutil
from websockets.sync.client import connect

import delete_soak
from run import HERE, ROOT, browser_env, request, running_server, seed


def isolated_cpu_sample(server, runner):
    renderers = [p for p in runner.children(recursive=True)
                 if "--type=renderer" in p.cmdline()]
    assert renderers, "No Chromium renderer to sample"
    processes = [server, *renderers]
    before = [sum(p.cpu_times()[:2]) for p in processes]
    start = time.monotonic()
    time.sleep(2)
    delta = [sum(p.cpu_times()[:2]) - cpu for p, cpu in zip(processes, before, strict=True)]
    assert all(p.is_running() for p in processes)
    return dict(elapsedSeconds=round(time.monotonic() - start, 4),
                serverCpuSeconds=delta[0], rendererCpuSeconds=sum(delta[1:]))


@contextmanager
def browser(server, phase, cycles, home):
    addr, token, _, env, node = server
    browser_env(env)
    command = [node, str(HERE / "wake_storm.mjs"), "http://" + addr, phase, str(cycles)]
    with subprocess.Popen(command, cwd=home, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, encoding="utf8") as child:
        tracked = psutil.Process(child.pid)
        events = queue.Queue()

        def read_events():
            for line in child.stdout:
                events.put(line)
            events.put(None)

        def send(message):
            print(json.dumps(message), file=child.stdin, flush=True)

        threading.Thread(target=read_events, daemon=True).start()
        try:
            send(token)
            yield tracked, events, send
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=15)
            except subprocess.TimeoutExpired:
                if tracked.is_running():  # checks the original creation time as well as the PID
                    tracked.terminate()
                child.wait(timeout=5)
        assert child.returncode == 0, child.returncode


def dispatch(server, method, **payload):
    addr, token = server[:2]
    with connect(f"ws://{addr}/ws?orchestrationProtocol=2",
                 additional_headers={"Authorization": f"Bearer {token}"},
                 proxy=None, open_timeout=5, close_timeout=3) as ws:
        request(ws, method, **payload)


def exercise(server, phase, args, home, workspace):
    addr, token, pid = server[:3]
    process = psutil.Process(pid)
    stress = phase == "storm"
    cycles = args.delete_rounds if stress else 3
    if stress:
        dispatch(server, "projects.mutate", type="project.create", commandId="wake-project",
                 projectId="wake", title="Wake", workspaceRoot=str(workspace))
        stress_repo = workspace.with_name("deletions")
        stress_repo.mkdir()
    else:
        seed(f"ws://{addr}/ws?orchestrationProtocol=2", token, workspace, "wake")

    load = sample = result = None
    with ThreadPoolExecutor(1) as pool, browser(server, phase, cycles, home) as session:
        runner, events, send = session
        while (line := events.get(timeout=75)) is not None:
            event = json.loads(line)
            if event["op"] == "idle":
                assert not stress and sample is None
                sample = isolated_cpu_sample(process, runner)
                print("Hidden idle", json.dumps(sample), flush=True)
                send(True)
            elif event["op"] == "rename":
                assert not stress
                dispatch(server, "orchestration.dispatchCommand", type="thread.metadata.update",
                         commandId=event["title"], threadId="thr_journey", title=event["title"])
                send(True)
            elif event["op"] == "startLoad":
                assert stress and load is None
                # Use this very server and database. The load phase keeps only a project
                # open, preserving the deletion suite's exact final table cardinalities.
                load = pool.submit(delete_soak.exercise, addr, token, pid, home, stress_repo,
                                   args.delete_rounds, args.concurrency)
                send(True)
            elif event["op"] == "progress":
                assert load is not None
                if load.done():
                    load.result()
                send(not load.done())
            elif event["op"] == "result":
                assert result is None
                result = event
                print(phase, json.dumps(result), flush=True)
            else:
                raise AssertionError(event)
        assert result and result["cycles"] >= cycles
        assert process.is_running()
        if stress:
            assert load is not None and result["overlapCycles"] > 0
            load.result()
        else:
            assert sample is not None


def run(args, phase):
    with tempfile.TemporaryDirectory(prefix="wake-", dir=args.scratch) as directory:
        home, workspace = Path(directory) / "home", Path(directory) / "project"
        home.mkdir()
        workspace.mkdir()
        scenario = "delete-soak" if phase == "storm" else "wake"
        with running_server(args.server, args.dist, scenario, home) as server:
            exercise(server, phase, args, home, workspace)
        log = (home / "server.log").read_text("utf8", errors="replace")
        assert "panicked at" not in log and "SQLITE_BUSY" not in log


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("dist", nargs="?", type=Path, default=ROOT / "apps/web/dist")
    parser.add_argument("--delete-rounds", type=int, default=0)
    parser.add_argument("--concurrency", type=int, default=4)
    parser.add_argument("--storm-only", action="store_true")
    args = parser.parse_args()
    if not __debug__ or args.delete_rounds < int(args.storm_only) or not 1 <= args.concurrency <= 4:
        parser.error("Assertions, non-negative rounds (positive for --storm-only) and 1-4 workers required")
    args.server = args.server.resolve(strict=True)
    args.dist = args.dist.resolve(strict=True)
    args.scratch = ROOT / ".tmp"
    args.scratch.mkdir(exist_ok=True)
    if not args.storm_only:
        run(args, "wake")
    if args.delete_rounds:
        run(args, "storm")
