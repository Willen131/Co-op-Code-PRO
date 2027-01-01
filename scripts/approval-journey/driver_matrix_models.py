"""Check Antigravity's live session catalogs on new sessions and resumed turns.

python -B scripts/approval-journey/driver_matrix_models.py target/debug/coop-server.exe
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import time

from websockets.sync.client import connect

from driver_matrix import DISPATCH, completed, send
from driver_matrix_peers import build_peers
from run import ROOT, isolated_home, request, running_server


def settings(home):
    binary = build_peers(home)
    profile = home / "profile"
    profile.mkdir()
    models = dict(currentModelId="current", availableModels=[
        dict(modelId="current"), dict(id="Agent-2.5-Pro"),
        dict(modelId="agent-xl"), dict(id="AGENT_XL"), dict(id="unsafe\n`name")])
    env = dict(JOURNEY_DRIVER="antigravity", JOURNEY_MODELS=json.dumps(models),
               JOURNEY_LOG=str(home / "models.log"))
    provider = dict(driver="antigravity", enabled=True, environment=[
        dict(name=key, value=value) for key, value in env.items()],
        config=dict(setupMode="external", binaryPath=str(binary), homePath=str(profile)))
    return dict(providerInstances=dict(antigravity=provider))


def expect_failure(db, command, reason):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        row = db.execute("SELECT status FROM orchestration_v2_projection_runs WHERE run_id=?",
                         ("run:" + command,)).fetchone()
        if row and row[0] in ("failed", "completed"):
            assert row[0] == "failed", command
            error, = db.execute(
                "SELECT json_extract(payload_json, '$.failure.message') "
                "FROM orchestration_v2_projection_turn_items WHERE run_id=? AND type='error'",
                ("run:" + command,)).fetchone()
            for fragment in (reason, "availableModels", "Agent-2.5-Pro", "agent-xl", "AGENT_XL", "unsafename"):
                assert fragment in error, error
            assert all(c.isprintable() and c != "`" for c in error), error
            return error
        time.sleep(0.05)
    raise TimeoutError(command)


def exercise(ws, db, home):
    cases = [
        ("antigravity-default", None, None), ("default", None, None),
        ("Current", None, None), ("agent_2_5_PRO", "Agent-2.5-Pro", None),
        ("AGENT_XL", "AGENT_XL", None), ("agent.xl", None, "ambiguous"),
        ("unlisted", None, "unavailable"),
    ]
    log = home / "models.log"
    for i, (model, expected, reason) in enumerate(cases):
        for load in (False, True):
            tid = f"model-{i}-{'load' if load else 'new'}"
            request(ws, DISPATCH, type="thread.create", threadId=tid, commandId="create-" + tid,
                    projectId="matrix", title=tid, providerInstanceId="antigravity",
                    runtimeMode="approval-required", interactionMode="default",
                    modelSelection=dict(instanceId="antigravity", model="antigravity-default"))
            if load:
                send(ws, tid, "seed-" + tid)
                completed(db, tid, "seed-" + tid)
            offset = log.stat().st_size if log.exists() else 0
            command = "check-" + tid
            send(ws, tid, command, modelSelection=dict(instanceId="antigravity", model=model))
            diagnostic = None
            if reason:
                diagnostic = expect_failure(db, command, reason)
            else:
                completed(db, tid, command)
            lines = log.read_bytes()[offset:].decode().splitlines()
            assert lines[0] == ("open|session/load" if load else "open|session/new"), (tid, lines[:1])
            configs = [json.loads(line[7:]) for line in lines if line.startswith("config|")]
            assert [entry["params"]["modelId"] for entry in configs] == (
                [expected] if expected else []), (tid, configs)
            assert sum("|turn|" in line for line in lines) == (0 if reason else 1), tid
            with (home / "models.jsonl").open("a", encoding="utf8") as stream:
                print(json.dumps(dict(model=model, opening=lines[0], configs=configs,
                                      diagnostic=diagnostic)), file=stream)
        print(model, "passed on session/new and session/load", flush=True)


def main(server):
    with isolated_home("models", ROOT / ".tmp/matrix") as (home, project):
        with running_server(server, ROOT / "apps/web/dist", "models", home,
                            settings=settings(home)) as (addr, token, *_):
            uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
            with connect(f"ws://{addr}/ws?orchestrationProtocol=2", proxy=None,
                         additional_headers={"Authorization": f"Bearer {token}"}) as ws, \
                    closing(sqlite3.connect(uri, uri=True)) as db:
                request(ws, "projects.mutate", type="project.create", commandId="create-project",
                        projectId="matrix", title="Matrix", workspaceRoot=str(project))
                exercise(ws, db, home)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Driver verification requires Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    main(parser.parse_args().server.resolve(strict=True))
