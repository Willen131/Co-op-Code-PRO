"""desktop_stability extension for command streaming, delegated work and native rollback."""
from contextlib import closing
import json
from pathlib import Path
import shutil
import sqlite3
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
THREAD = "combined-thread"
GATES = ("subscribed", "partial", "locked", "compiling", "terminal")


def setup(home, dist):
    for directory in (home, dist):
        assert directory.resolve(strict=True).is_relative_to(ROOT / ".tmp")
    project = home / "project"
    # desktop.prepare owns the fresh repository shared by all desktop extensions.
    assert project.resolve(strict=True).parent == home
    assert (project / ".git").resolve(strict=True).parent == project
    assert {path.name for path in project.iterdir()} == {".git"}
    (project / "checkpoint.txt").write_text("Combined exercise\n", encoding="utf8")
    node = shutil.which("node")
    assert node
    settings_file = home / "userdata/settings.json"
    settings = json.loads(settings_file.read_text("utf8"))
    settings["agentPresets"] = [dict(id="sec-audit", name="Security review", readOnly=True,
        modelSelection=dict(instanceId="codex", model="gpt-6-astra"),
        skills=["review"], instructions="CHECK_PRIVATE_INSTRUCTIONS", maxToolCalls=7)]
    settings_file.write_text(json.dumps(settings), encoding="utf8")
    peer = HERE / "combined_codex.mjs"
    (home / "codex.cmd").write_text(f'@echo off\r\n"{node}" "{peer}" "%~dp0." %*\r\n', encoding="utf8", newline="")
    script = (HERE / "combined_web.mjs").read_text("utf8")
    with (dist / "journey.js").open("a", encoding="utf8") as out:
        out.write("\n" + script.replace("COMBINED_WORKSPACE", json.dumps(str(project))) + "\n")
    return dict(threadId=THREAD, peer=peer.name)


def events(home):
    path = home / "combined-peer.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text("utf8").splitlines(keepends=True) if line.endswith("\n")]


def wait_report(home, recovery):
    deadline = time.monotonic() + 80
    seen = []
    report = {}
    while time.monotonic() < deadline:
        try:
            doc = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
            settings = doc.get("settings", doc)
            report = settings.get("combined", {})
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            time.sleep(0.05)
            continue
        if report and report["documentId"] == settings.get("desktopStability", {}).get("documentId"):
            if report.get("error"):
                raise AssertionError(report)
            assert report["recovery"] == recovery
            step = report["step"]
            if step in GATES and step not in seen:
                assert step == GATES[len(seen)] and not recovery, (step, seen)
                seen.append(step)
                (home / ("combined-" + step)).touch(exist_ok=False)
            if step == "ready":
                assert recovery or tuple(seen) == GATES, seen
                return report
        for row in events(home):
            if row.get("error"):
                raise AssertionError((report, row["error"]))
        time.sleep(0.05)
    raise TimeoutError(("combined journey", report, events(home)[-2:]))


def before_tray(home):
    report = wait_report(home, False)
    rows = events(home)
    commands = [r for r in rows if r.get("name") == "task_cancel"]
    assert len(commands) == 4
    first, replay, conflict, sibling = commands
    assert first == replay and first["success"] and "reason" not in first["input"]
    assert sibling["success"] and sibling["input"]["reason"] == "Combined exercise complete"
    assert not conflict["success"] and conflict["input"]["taskId"] == sibling["input"]["taskId"]
    assert "clientRequestId already used for another task" in conflict["result"], conflict
    assert conflict["input"]["clientRequestId"] == first["input"]["clientRequestId"]
    assert {w["taskId"] for w in report["workers"]} == {r["result"]["taskId"] for r in (first, sibling)}
    locked, compiling, surviving = [r["result"] for r in rows if r.get("name") == "task_status"]
    assert locked["progress"]["waitingReason"] == "build_lock"
    assert "waitingReason" not in compiling["progress"] and surviving["status"] == "running"
    report.update(waiting=locked["progress"]["waitingDetail"], guidance=locked["next"],
                  recoveredProgress=compiling["progress"], conflict=conflict["result"],
                  cancellations=[first["input"], sibling["input"]])
    return report


def after_rebuild(home):
    return wait_report(home, True)


def verify(home):
    rows = events(home)
    assert not any("error" in row for row in rows)
    starts = [row for row in rows if row.get("child") == "parent"]
    assert len(starts) == 2
    assert [row["reverted"] for row in rows if "reverted" in row] == [starts[1]["turnId"]]
    assert json.loads((home / "combined-history").read_text("utf8")) == [{"id": starts[0]["turnId"]}]
    output = "".join(row["stdout"] for row in rows if "stdout" in row)
    assert output == "Blocking waiting for file lock on build directory token=PRIVATE_SENTINEL\nCompiling combined\n"
    url = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(url, uri=True)) as db:
        runs = db.execute("SELECT status FROM orchestration_v2_projection_runs "
                          "WHERE thread_id=? ORDER BY ordinal", (THREAD,)).fetchall()
        assert runs == [("completed",), ("rolled_back",)], runs
        workers = db.execute("SELECT child_thread_id, status, payload_json FROM "
                             "orchestration_v2_projection_subagents WHERE thread_id=?", (THREAD,)).fetchall()
        assert len(workers) == 2
        delegated = [r["result"] for r in rows if r.get("name") == "delegate_task" and r["success"]]
        assert len(delegated) == 2
        readonly = delegated[1]["childThreadId"]
        thread_data, = db.execute("SELECT payload_json FROM orchestration_v2_projection_threads "
                                  "WHERE thread_id=?", (readonly,)).fetchone()
        projected = json.loads(thread_data)
        assert {"coop:preset:sec-audit", "coop:read-only"}.issubset(projected["tags"])
        assert (projected["interactionMode"], projected["runtimeMode"]) == ("plan", "approval-required")
        run_data, = db.execute("SELECT payload_json FROM orchestration_v2_projection_runs "
                               "WHERE thread_id=?", (readonly,)).fetchone()
        assert json.loads(run_data)["presetBudget"]["maxToolCalls"] == 7
        for thread, status, raw in workers:
            assert status in ("cancelled", "interrupted")
            assert json.loads(raw)["completionDelivery"]["state"] == "disposed"
            child, = db.execute("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?", (thread,))
            assert child[0] in ("cancelled", "interrupted")
        command, = db.execute("SELECT status,payload_json FROM orchestration_v2_projection_turn_items "
                              "WHERE thread_id IN (?,?) AND type='command_execution'",
                              tuple(worker[0] for worker in workers))
        assert command[0] == "completed" and json.loads(command[1])["output"] == output
    interrupts = sorted(row["interrupt"] for row in rows if "interrupt" in row)
    assert interrupts == ["A", "B"], interrupts
    return dict(parentRuns=runs, workers=len(workers), outputBytes=len(output), reverted=starts[1]["turnId"],
                interrupts=interrupts)
