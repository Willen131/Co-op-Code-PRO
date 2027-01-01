"""Windows E2E with Python websockets, Node 22.13+, and Playwright Chromium.

python -B scripts/approval-journey/run.py target/debug/coop-server.exe apps/web/dist

Append A for Grok Plan and session permissions, B or B-esc for dismissal,
C for parent review and user takeover, D for reconnection, E for an interrupted plan,
F for delegation, or G for delegation under pressure followed by plan recovery.
G injects one ACP 429 and verifies all twelve tasks finish after the retry.
H deletes a parent and both delegated conversations by default. H-child and H-direct
check cache eviction on a child route with and without confirmation. H-batch
also selects an independent conversation. H-keep
unchecks the option and verifies the children survive as independent threads.
"""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import secrets
import shlex
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import threading

from websockets.sync.client import connect

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / "target/approval-verification/journey"
DELETE_CASES = ("H", "H-child", "H-direct", "H-batch", "H-keep")
SCENARIOS = ("A", "B", "B-esc", "C", "D", "E", "F", "G", *DELETE_CASES)


def request(ws, tag, **payload):
    request_id = payload.get("commandId", secrets.token_hex(8))
    ws.send(json.dumps(dict(_tag="Request", id=request_id, tag=tag, payload=payload, headers=[])))
    response = json.loads(ws.recv(timeout=15))
    if response.get("exit", {}).get("_tag") != "Success":
        raise RuntimeError(response)
    return response["exit"].get("value")


def seed(url, token, workspace, scenario):
    with connect(url, additional_headers={"Authorization": f"Bearer {token}"},
                 proxy=None, open_timeout=5, close_timeout=3) as ws:
        def rpc(tag, **payload):
            return request(ws, tag, **payload)
        rpc("projects.mutate", type="project.create", commandId="create-project",
            projectId="proj_journey", title="Journey", workspaceRoot=str(workspace))
        provider, model = ("grok", "grok-build") if scenario == "A" else ("codex", "gpt-6-astra")
        if scenario in DELETE_CASES:
            rpc("orchestration.dispatchCommand", type="thread.create", commandId="create-control",
                threadId="thr_control", projectId="proj_journey", title="Journey control",
                providerInstanceId=provider, runtimeMode="approval-required", interactionMode="default",
                modelSelection=dict(instanceId=provider, model=model))
        if scenario == "H-batch":
            rpc("orchestration.dispatchCommand", type="thread.create", commandId="create-extra",
                threadId="thr_extra", projectId="proj_journey", title="Journey extra",
                providerInstanceId=provider, runtimeMode="approval-required", interactionMode="default",
                modelSelection=dict(instanceId=provider, model=model))
        rpc("orchestration.dispatchCommand", type="thread.create", commandId="create-thread",
            threadId="thr_journey", projectId="proj_journey", title="Journey requests",
            providerInstanceId=provider, runtimeMode="full-access" if scenario=="C" else "approval-required",
            interactionMode="plan" if scenario=="A" else "default",
            modelSelection=dict(instanceId=provider, model=model))
        if scenario == "A":
            # Start the read-only Plan turn before opening the Grok composer.
            # The composer selects default mode when it sends a new Grok turn.
            rpc("orchestration.dispatchCommand", type="message.dispatch", commandId="plan-turn",
                threadId="thr_journey", messageId="plan-message", text="BEGIN PLAN",
                createdBy="user", creationSource="web", attachments=[],
                dispatchMode=dict(type="start_immediately"))


def verify_batch(home, answers, scenario):
    pressure = scenario == "G"
    handles = []
    for i in range(100, 112):
        result = answers[i]["result"]
        assert result["success"], result
        handles.append(json.loads(result["contentItems"][0]["text"])["taskId"])
    assert len(set(handles)) == 12, handles
    for i, task in enumerate(handles):
        wait = answers[200 + i]["result"]
        report = json.loads(wait["contentItems"][0]["text"])
        if i in (0, 2) or (scenario == "C" and i == 4):
            assert report["status"] == "waiting", report
            wait = answers[220 + i]["result"]
            report = json.loads(wait["contentItems"][0]["text"])
        if i == 1 and pressure:
            assert report["status"] == "failed" and report["taskId"] == task
            task = json.loads(answers[401]["result"]["contentItems"][0]["text"])["taskId"]
            assert task not in handles
            report = json.loads(answers[402]["result"]["contentItems"][0]["text"])
        assert report["status"] == "completed" and report["taskId"] == task, report
        assert report["providerInstanceId"] == ("antigravity" if i % 2 else "codex"), report
        assert report["summary"] == f"Worker {i} done.", report
    expected_answers = {"alpha": {"answers": ["Cobalt"]}, "beta": {"answers": ["Standard"]}}
    assert answers[77]["result"] == {"answers": expected_answers if scenario != "F" else {}}, answers[77]
    assert answers[78]["result"] == {"decision": "accept"}
    if scenario == "C":
        assert answers[74]["result"] == {"decision": "accept"}
        listed = json.loads(answers[230]["result"]["contentItems"][0]["text"])["pending"]
        assert len(listed) == 2
        assert json.loads(answers[231]["result"]["contentItems"][0]["text"]) == {"action":"approve"}
        frames = [json.loads(line) for line in (home / "sent.jsonl").read_text("utf8").splitlines()]
        commands = [f["payload"] for f in frames if f.get("tag") == "orchestration.dispatchCommand"]
        takeover = [c for c in commands if c["type"] == "runtime-request.parent-review.takeover"]
        assert len(takeover) == 1
        approved = [c for c in commands if c.get("decision") == "accept"]
        assert len(approved) == 1 and approved[0]["requestId"] == takeover[0]["requestId"]
        assert takeover[0]["threadId"] == json.loads(answers[102]["result"]["contentItems"][0]["text"])["childThreadId"]
    acp = [json.loads(row) for row in (home / "acp.jsonl").read_text("utf8").splitlines()]
    expected_workers = ([1] if pressure else []) + list(range(1, 12, 2))
    assert sorted(int(r["worker"]) for r in acp if "worker" in r) == expected_workers
    if pressure:
        for file in ("phases.jsonl", "launches.jsonl"):
            text = (home / file).read_text("utf8")
            assert "queued_for_slot" in text and "rate_limited_backoff" in text, text[:250]


def verify_grok(home):
    wire = [json.loads(line) for line in (home / "grok.jsonl").read_text("utf8").splitlines()]
    incoming = [entry["received"] for entry in wire if "received" in entry]
    assert [row["mode"] for row in incoming if row.get("method") == "session/set_mode"] == ["plan"]
    assert [row["session"] for row in incoming if row.get("method") == "session/load"] == ["journey-grok"]
    assert [row["session"] for row in incoming if row.get("method") == "session/prompt"] == ["journey-grok"] * 2
    frames = [json.loads(line) for line in (home / "sent.jsonl").read_text("utf8").splitlines()]
    commands = [f["payload"] for f in frames if f.get("tag") == "orchestration.dispatchCommand"]
    decisions = [c["decision"] for c in commands if c["type"] == "runtime-request.respond" and "decision" in c]
    assert decisions == ["accept", "acceptForSession"], decisions
    answers = [entry["received"]["result"] for entry in wire
               if "result" in entry.get("received", {})]
    assert len(answers) == 3, answers
    assert answers[0]["answers"] == {"Design color?": "Cobalt"}
    assert answers[1] == {"outcome": "approved"}
    assert answers[2] == {"outcome": {"outcome": "selected", "optionId": "session"}}
    updates = [entry["sent"]["params"]["update"] for entry in wire
               if entry.get("sent", {}).get("method") == "session/update"]
    assert [v["toolCallId"] for v in updates if v.get("status") == "completed"] == ["first","second"]
    assert sum(row.get("sent",{}).get("method")=="session/request_permission" for row in wire)==1


def verify_deletion(home, scenario, received):
    answers = [row for row in received if "method" not in row]
    assert [row["id"] for row in answers] == [100, 200, 102, 202, 77], answers
    assert answers[-1]["result"]["answers"] == {
        "alpha": {"answers": ["Orange"]}, "beta": {"answers": ["Standard"]},
    }, answers[-1]
    children = set()
    for worker, (spawn, wait) in zip((0, 2), (answers[:2], answers[2:4])):
        assert spawn["result"]["success"] and wait["result"]["success"], (spawn, wait)
        task = json.loads(spawn["result"]["contentItems"][0]["text"])
        report = json.loads(wait["result"]["contentItems"][0]["text"])
        assert report["status"] == "completed" and report["taskId"] == task["taskId"], report
        assert report["summary"] == f"Worker {worker} done.", report
        children.add(task["childThreadId"])
    assert len(children) == 2, children
    frames = [json.loads(line) for line in (home / "sent.jsonl").read_text("utf8").splitlines()]
    deletes = [frame["payload"] for frame in frames
               if frame.get("tag") == "orchestration.dispatchCommand"
               and frame["payload"]["type"] == "thread.delete"]
    roots = {"thr_journey", "thr_extra"} if scenario == "H-batch" else {"thr_journey"}
    assert sorted(row["threadId"] for row in deletes) == sorted(roots), deletes
    selected = set() if scenario == "H-keep" else children
    for row in deletes:
        expected = selected if row["threadId"] == "thr_journey" else set()
        assert sorted(row.get("delegatedThreadIds", [])) == sorted(expected), deletes
    return selected | roots, children - selected


def verify_deleted_rows(connection, deleted, retained):
    tombstones = connection.execute("SELECT thread_id FROM orchestration_v2_deleted_thread_ids")
    assert {row[0] for row in tombstones} == deleted, deleted
    threads = dict(connection.execute(
        "SELECT thread_id, payload_json FROM orchestration_v2_projection_threads"
    ))
    assert set(threads) == retained | {"thr_control"}, threads.keys()
    for child in retained:
        lineage = json.loads(threads[child])["lineage"]
        assert lineage["parentThreadId"] is None and lineage["relationshipToParent"] is None, child
        assert lineage["rootThreadId"] == child, lineage
        assert connection.execute(
            "SELECT count(*) FROM orchestration_v2_projection_runs "
            "WHERE thread_id=? AND status='completed'", (child,)
        ).fetchone()[0] > 0, child
    assert not connection.execute("SELECT 1 FROM orchestration_v2_projection_subagents").fetchone()
    for table in ("messages", "runs", "nodes", "run_attempts", "provider_turns", "turn_items",
                  "provider_sessions", "provider_session_bindings", "provider_threads",
                  "runtime_requests", "plans", "checkpoints", "checkpoint_scopes", "context_handoffs"):
        owners = connection.execute(f"SELECT DISTINCT thread_id FROM orchestration_v2_projection_{table}")
        stale = {row[0] for row in owners} & deleted
        assert not stale, (table, stale)
    for table in ("provider_session_runtime", "orchestration_v2_turn_item_positions"):
        stale = {row[0] for row in connection.execute(f"SELECT DISTINCT thread_id FROM {table}")} & deleted
        assert not stale, (table, stale)


def verify(home, scenario):
    if scenario == "A":
        verify_grok(home)
        verify_projection(home, scenario, ["resolved"] * 3)
        return
    wire = [json.loads(line) for line in (home / "wire.jsonl").read_text("utf8").splitlines()]
    received = [row["received"] for row in wire if "received" in row]
    questions = [row["sent"] for row in wire
                 if row.get("sent", {}).get("method") == "item/tool/requestUserInput"]
    batch = scenario in ("C", "F", "G")
    resume = scenario in ("E", "G")
    ids = {"E": [77, 88], "G": [77, 79, 88]}.get(scenario, [77])
    assert [q["id"] for q in questions] == ids, questions
    if scenario in DELETE_CASES:
        verify_projection(home, scenario, [], verify_deletion(home, scenario, received))
        return
    turn = questions[-2 if resume else 0]["params"]["turnId"]
    if resume or batch:
        answers = {row["id"]: row for row in received if "method" not in row}
        if resume:
            assert questions[-1]["params"]["turnId"] == turn
            assert answers[88]["error"]["code"] == -32602, answers
        if batch:
            verify_batch(home, answers, scenario)
        assert all(answers[n]["result"]["success"] for n in (80, 81, 82))
        received = [row for row in received if "method" in row]
    methods = [row.get("method") for row in received]
    if batch:
        expected = ["resolved", "resolved"]
        if scenario=="C":
            expected.append("resolved")
        if resume:
            expected.append("expired")
            assert any(row["method"] == "turn/interrupt" and row["params"]["turnId"] == turn
                       for row in received)
    elif scenario in ("D", "E"):
        assert methods == ["turn/start", "turn/interrupt", "turn/start"], methods
        assert received[1]["params"]["turnId"] == turn
        assert received[2]["params"]["input"][0]["text"].endswith("NEXT")
        expected = ["expired"]
    else:
        assert methods == ["turn/start", None, "turn/steer"], methods
        assert received[1] == {"id": questions[0]["id"], "result": {"answers": {}}}
        assert received[2]["params"]["expectedTurnId"] == turn
        assert received[2]["params"]["input"][0]["text"] == "STEER"
        expected = ["resolved"]
    if resume:
        prompts = [row["params"]["input"][0]["text"] for row in received
                   if row.get("method") == "turn/start"]
        assert any("Active plan: 1/3" in text and text.endswith("NEXT") for text in prompts)

    verify_projection(home, scenario, expected)


def verify_projection(home, scenario, expected, deletion=None):
    batch = scenario in ("C", "F", "G")
    resume = scenario in ("E", "G")
    database = (home / "userdata/statev2.sqlite").as_uri()
    connection = sqlite3.connect(database + "?mode=ro", uri=True)
    try:
        assert connection.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        if deletion is not None:
            verify_deleted_rows(connection, *deletion)
        requests = connection.execute(
            "SELECT status FROM orchestration_v2_projection_runtime_requests"
        ).fetchall()
        with (home / "projection.jsonl").open("w", encoding="utf8") as log:
            for table in ("runs", "runtime_requests", "subagents", "plans"):
                states = connection.execute(
                    f"SELECT status,count(*) FROM orchestration_v2_projection_{table} GROUP BY status"
                ).fetchall()
                print(json.dumps({table: dict(states)}), file=log)
        assert sorted(row[0] for row in requests) == sorted(expected), requests
        if batch:
            children = connection.execute(
                "SELECT status FROM orchestration_v2_projection_subagents"
            ).fetchall()
            assert sorted(children) == [("completed",)] * 12 + ([("failed",)] if resume else []), children
        if resume or batch:
            final = connection.execute(
                "SELECT payload_json FROM orchestration_v2_projection_plans WHERE status<>'superseded'"
            ).fetchall()
            assert len(final) == 1, final
            assert json.loads(final[0][0])["status"] == "completed"
            assert [s["status"] for s in json.loads(final[0][0])["steps"]] == ["completed"] * 3
            with (home / "plans.jsonl").open("a", encoding="utf8") as log:
                print(final[0][0], file=log)
        for table in ("projection_runs", "projection_nodes", "projection_turn_items", "effect_outbox"):
            open_rows = connection.execute(
                f"SELECT status FROM orchestration_v2_{table} "
                "WHERE status IN ('queued','pending','running','starting','waiting')"
            ).fetchall()
            assert not open_rows, (table, open_rows)
    finally:
        connection.close()
    print(f"{scenario} passed, requests {requests}, no pending work", flush=True)


@contextmanager
def isolated_home(scenario, out_dir=OUT):
    out_dir = out_dir.resolve()
    if not out_dir.is_relative_to(ROOT):
        raise ValueError(f"Output dir must live inside repo: {out_dir}")
    out_dir.mkdir(parents=True, exist_ok=True)
    evidence = Path(tempfile.mkdtemp(dir=out_dir, prefix=scenario + "-"))
    print("Evidence:", evidence, flush=True)
    # Keep the database and browser profile out of the user's system temp directory.
    with tempfile.TemporaryDirectory(dir=evidence, prefix="home-") as tmp, \
         tempfile.TemporaryDirectory(dir=evidence, prefix="project-") as project:
        home = Path(tmp)
        try:
            yield home, Path(project)
        finally:
            for path in home.iterdir():
                if path.is_file() and path.suffix in (".jsonl", ".log", ".png"):
                    shutil.copyfile(path, evidence / path.name)


def browser_env(env):
    if os.name == "nt":
        # Edge resolves its default data directory through Windows known folders
        # before deciding whether the isolated debugging pipe is permitted.
        profile = Path(env["TEMP"]) / "browser-user"
        (profile / "AppData" / "Local").mkdir(parents=True, exist_ok=True)
        env.update(USERPROFILE=str(profile), HOME=str(profile))
    executable = os.environ.get("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH")
    if executable:
        env["PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH"] = str(Path(executable).resolve(strict=True))
    elif browsers := _playwright_browsers_path():
        env["PLAYWRIGHT_BROWSERS_PATH"] = browsers


def _playwright_browsers_path():
    configured = os.environ.get("PLAYWRIGHT_BROWSERS_PATH")
    if configured:
        return configured
    if os.name == "nt":
        return str(ROOT / ".tmp/ms-playwright")
    if sys.platform == "darwin":
        home = os.environ.get("HOME")
        return str(Path(home) / "Library/Caches/ms-playwright") if home else None
    cache_home = os.environ.get("XDG_CACHE_HOME")
    if cache_home:
        return str(Path(cache_home) / "ms-playwright")
    home = os.environ.get("HOME")
    return str(Path(home) / ".cache/ms-playwright") if home else None


def _write_node_wrapper(home, name, script, node):
    if os.name == "nt":
        wrapper = home / f"{name}.cmd"
        wrapper.write_text(f'@echo off\r\n"{node}" "{script}" "%~dp0." %*\r\n',
                           encoding="utf8", newline="")
        return wrapper
    wrapper = home / name
    wrapper.write_text(
        f"#!/bin/sh\nexec {shlex.quote(str(node))} {shlex.quote(str(script))} {shlex.quote(str(home))} \"$@\"\n",
        encoding="utf8", newline="\n")
    wrapper.chmod(wrapper.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return wrapper


@contextmanager
def running_server(exe, dist, scenario, home, *, restart=False, settings=None):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("node executable not found on PATH")
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC")
           if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME", "TEMP",
                "TMP", "PATH"):
        env[key] = str(home)
    userdata = home / "userdata"
    if restart:
        assert (userdata / "statev2.sqlite").is_file()
    else:
        userdata.mkdir()
    (home / "scenario").write_text(scenario, encoding="utf8")
    if settings is None:
        binary = _write_node_wrapper(home, "codex", HERE / "codex.mjs", node)
        settings = dict(providerInstances=dict(codex=dict(driver="codex", enabled=True,
                        config=dict(binaryPath=str(binary), setupMode="external"))))
    if scenario == "A":
        grok = _write_node_wrapper(home, "grok", HERE / "grok.mjs", node)
        settings["providerInstances"]["grok"] = dict(
            driver="grok", enabled=True, config=dict(binaryPath=str(grok), setupMode="external"))
    if scenario == "G":
        env.update(COOP_EFFECT_PRIMARY_SOFT="3", COOP_EFFECT_PRIMARY_HARD="5",
                   COOP_EFFECT_PRIMARY_SLOT_WAIT_MS="500")
    if scenario in ("C", "F", "G"):
        acp = _write_node_wrapper(home, "agy", HERE / "antigravity.mjs", node)
        settings["providerInstances"]["antigravity"] = dict(
            driver="antigravity", enabled=True, config=dict(binaryPath=str(acp), setupMode="external"))
    (userdata / "settings.json").write_text(json.dumps(settings), encoding="utf8")
    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    popen_extra = {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}
    with (home / "server.log").open("wb") as log, subprocess.Popen(
        [str(exe), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0",
         "--external-mcp-port", "0"], env=env, cwd=home,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log, **popen_extra,
    ) as server:
        try:
            config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=0,
                          noBrowser=True, staticAssetsDir=str(dist), desktopBootstrapToken=token,
                          desktopBootstrapSecret=secret, desktopReadinessSecret=secret)
            server.stdin.write((json.dumps(config) + "\n").encode())
            server.stdin.close()
            ready_queue = queue.Queue()
            threading.Thread(target=lambda: ready_queue.put(server.stdout.readline()),
                             daemon=True).start()
            ready = json.loads(ready_queue.get(timeout=20))
            if ready["type"] != "serverReady" or ready["host"] != "127.0.0.1":
                raise RuntimeError("Expected a loopback server")
            origin = f"127.0.0.1:{ready['port']}"
            yield origin, token, server.pid, env, node
        finally:
            if server.poll() is None:
                server.terminate()
                server.wait(timeout=10)


def remove_promoted_families(origin, token, home):
    with connect(f"ws://{origin}/ws?orchestrationProtocol=2",
                 additional_headers={"Authorization": f"Bearer {token}"},
                 proxy=None, open_timeout=5, close_timeout=3) as ws:
        db = sqlite3.connect((home / "userdata/statev2.sqlite").as_uri() + "?mode=ro", uri=True)
        try:
            ids = [row[0] for row in db.execute(
                "SELECT thread_id FROM orchestration_v2_projection_threads ORDER BY thread_id")]
            assert len(ids) == 3 and "thr_control" in ids, ids
            for tid in ids:
                family = request(ws, "orchestration.getThreadFamily", threadId=tid, includeArchived=True)
                assert [row["id"] for row in family["threads"]] == [tid], family
                request(ws, "orchestration.dispatchCommand", type="thread.delete",
                        commandId=f"remove-{tid}", threadId=tid)
            request(ws, "projects.mutate", type="project.delete", projectId="proj_journey",
                    commandId="delete-project")
            assert db.execute("SELECT count(*) FROM orchestration_v2_projection_threads").fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM projection_projects WHERE deleted_at IS NULL").fetchone() == (0,)
            assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            print("Promoted families and project removed on first attempt", flush=True)
        finally:
            db.close()


def run(exe, dist, scenario, home, workspace):
    with running_server(exe, dist, scenario, home) as (origin, token, _, env, node):
        seed(f"ws://{origin}/ws?orchestrationProtocol=2", token, workspace, scenario)
        browser_env(env)
        subprocess.run([node, str(HERE / "browser.mjs"), f"http://{origin}", scenario],
                       env=env, cwd=home, input=token.encode(), check=True, timeout=120)
        verify(home, scenario)
        if scenario == "H-keep":
            remove_promoted_families(origin, token, home)


if __name__ == "__main__":
    if not __debug__:
        sys.exit("Journey verification requires Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("dist", type=Path)
    parser.add_argument("scenario", choices=SCENARIOS, nargs="?")
    parser.add_argument("--out-dir", type=Path, default=OUT)
    args = parser.parse_args()
    for case in [args.scenario] if args.scenario else SCENARIOS:
        with isolated_home(case, args.out_dir) as (directory, project):
            run(args.server.resolve(strict=True), args.dist.resolve(strict=True), case, directory, project)
