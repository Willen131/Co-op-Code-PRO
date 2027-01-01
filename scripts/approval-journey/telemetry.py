"""Exercise real stream timing, skill reads, transcript rollback and usage-limit recovery.

python -B scripts/approval-journey/telemetry.py --server target/debug/coop-server.exe
"""
import argparse
from datetime import datetime
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time

from queue_resume import Gateway, dispatch
from run import HERE, ROOT, _write_node_wrapper, browser_env, request, running_server, seed


def start(gateway, key, text):
    with gateway.socket() as ws:
        dispatch(ws, "message.dispatch", key, messageId=key, text=text,
                 createdBy="user", creationSource="web", attachments=[],
                 dispatchMode=dict(type="start_immediately"))


def wait_until(gateway, label, matches):
    deadline = time.monotonic() + 20
    while True:
        projection = gateway.snapshot()["projection"]
        if matches(projection):
            return projection
        if time.monotonic() >= deadline:
            states = [(r["id"], r["status"], r.get("failure")) for r in projection["runs"]]
            thread = projection["thread"]
            raise TimeoutError(f"{label}: {states}, recovery={thread.get('limitRecovery')}, "
                               f"rollback={thread.get('rollbackFailure')}")
        time.sleep(0.1)


def peer_events(home):
    return [json.loads(line) for line in (home / "peer.jsonl").read_text("utf8").splitlines()]


def check_skills(gateway, project, projection, expected):
    hits = projection["telemetry"]["skillUsages"]
    assert {s["name"]: s["usageCount"] for s in hits} == expected, hits
    with gateway.socket() as ws:
        catalog = request(ws, "provider.skills.list", instanceId="codex", cwd=str(project))
    skills = {s["name"]: s for s in catalog["skills"]}
    for name in ("retained", "raw-read"):
        skill = skills[name]
        assert skill["usageCount"] == expected.get(name, 0), skill
        assert bool(skill.get("lastUsedAt")) == (name in expected), skill


def check_timing(gateway):
    start(gateway, "measure", "probe-measure $retained")
    projection = wait_until(gateway, "first checkpoint",
                            lambda p: any(c.get("appRunOrdinal") == 1 for c in p["checkpoints"]))
    turn, = projection["providerTurns"]
    assert turn["status"] == "completed", turn
    ms = turn["turnTokenUsage"]["outputDurationMs"]
    # Count both 300 ms delta pairs and exclude the 1600 ms tool execution.
    assert 450 <= ms <= 1200, ms
    totals = projection["telemetry"]
    assert totals["totalOutputDurationMs"] == ms, totals
    assert totals["timedOutputTokens"] == totals["totalOutputTokens"] == 60, totals
    assert totals["totalInputTokens"] == 240 and totals["totalCachedInputTokens"] == 50
    print(f"Two segments measured {ms} ms, 60 timed tokens, {60000 / ms:.1f} tok/s", flush=True)
    return next(c for c in projection["checkpoints"] if c.get("appRunOrdinal") == 1), ms


def check_rollback(gateway, project, home, checkpoint):
    with gateway.socket() as ws:
        dispatch(ws, "checkpoint.rollback", "rewind", checkpointId=checkpoint["id"],
                 scopeId=checkpoint["scopeId"], restoreFiles=False)
    projection = wait_until(gateway, "rewind",
                            lambda p: any(r["status"] == "rolled_back" for r in p["runs"]))
    events = peer_events(home)
    assert events[-1]["reverted"] == events[1]["turnId"]
    assert projection["telemetry"]["turnCount"] == 1
    check_skills(gateway, project, projection, {"retained": 1})
    print("Native revert removed the raw read from thread and provider skill counts", flush=True)


def check_quota(gateway, home):
    with gateway.socket() as ws:
        request(ws, "server.updateSettings", patch=dict(autoResumeLimitedThreads=True,
                                                       snoozeLimitedThreads=True))
    start(gateway, "quota", "probe-quota")
    pending = wait_until(gateway, "usage limit defaults",
                         lambda p: (p["thread"].get("limitRecovery") or {}).get("autoResume"))
    limited, = [r for r in pending["runs"] if r["status"] == "failed"]
    recovery = pending["thread"]["limitRecovery"]
    assert limited["failure"]["class"] == "usage_limit"
    assert recovery["runId"] == limited["id"] and recovery["snooze"]
    reset = peer_events(home)[-1]["resetAt"]
    assert pending["thread"]["snoozedUntil"] == recovery["resetAt"] == reset
    due = datetime.fromisoformat(reset.replace("Z", "+00:00")).timestamp()
    assert time.time() < due
    # Wait for the peer's own journal to change with no browser, socket or RPC attached.
    journal = home / "peer.jsonl"
    before = journal.stat().st_size
    time.sleep(max(0, due - time.time()))
    deadline = time.monotonic() + 15
    while journal.stat().st_size == before:
        if time.monotonic() > deadline:
            raise TimeoutError(f"No automatic provider request after {reset}")
        time.sleep(0.05)
    finished = wait_until(gateway, "automatic provider completion", lambda p: any(
        r.get("usageLimitContinuationOfRunId") == limited["id"] and r["status"] == "completed"
        for r in p["runs"]))
    resumed, = [r for r in finished["runs"] if r.get("usageLimitContinuationOfRunId")]
    assert resumed["providerThreadId"] == limited["providerThreadId"]
    assert resumed["manualContinuationOfRunId"] == limited["id"]
    assert any(m["text"] == "Quota continuation finished" and m["runId"] == resumed["id"]
               for m in finished["messages"])
    starts = [row for row in peer_events(home) if "label" in row]
    assert [row["label"] for row in starts] == ["measure", "skill", "quota", "resumed"]
    lag = starts[-1]["at"] - round(due * 1000)
    assert 0 <= lag < 15000, lag
    print(f"Usage limit snoozed until {reset}, one automatic continuation after {lag} ms", flush=True)


def run(server, dist, sandbox):
    home, project = sandbox / "home", sandbox / "project"
    home.mkdir()
    # Isolate Git discovery too. No hooks, global templates or repository overrides.
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
    env.update(HOME=str(home), USERPROFILE=str(home), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull)
    subprocess.run(["git", "init", "--quiet", "--template=", str(project)], env=env, check=True)
    for name in ("raw-read", "retained"):
        skill = project / ".agents/skills" / name / "SKILL.md"
        skill.parent.mkdir(parents=True)
        skill.write_text(f"---\nname: {name}\ndescription: Journey skill\n---\n$quoted-only\n",
                         encoding="utf8")
    with running_server(server, dist, "telemetry", home) as (address, token, _, env, node):
        wrapper = _write_node_wrapper(home, "peer", HERE / "telemetry_codex.mjs", node)
        wrapper.replace(home / ("codex" + wrapper.suffix))
        gateway = Gateway(address, token)
        seed(gateway.url, token, project, "telemetry")
        checkpoint, ms = check_timing(gateway)
        start(gateway, "skill", "probe-skill")
        measured = wait_until(gateway, "skill checkpoint",
                              lambda p: any(c.get("appRunOrdinal") == 2 for c in p["checkpoints"]))
        offset = peer_events(home)[-1]["offset"]
        assert offset > 16 * 1024
        check_skills(gateway, project, measured, {"retained": 1, "raw-read": 1})
        print(f"SKILL.md at offset {offset} counted once across started and completed", flush=True)
        browser_env(env)

        def browser(phase):
            subprocess.run([node, str(HERE / "telemetry_browser.mjs"), "http://" + address,
                            str(ms), phase], cwd=home, env=env, input=token.encode(),
                           check=True, timeout=90)

        browser("before")
        check_rollback(gateway, project, home, checkpoint)
        browser("after")
        check_quota(gateway, home)
    log = (home / "server.log").read_text("utf8", errors="replace")
    assert "panicked at" not in log and "SQLITE_BUSY" not in log


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--dist", type=Path, default=ROOT / "apps/web/dist")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    out = ROOT / ".tmp/quota"
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out, prefix="telemetry-") as temp:
        run(args.server.resolve(strict=True), args.dist.resolve(strict=True), Path(temp))
