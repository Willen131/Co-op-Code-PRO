"""Exercise async Codex questions against a local server, Chromium and a stdio peer.

python -B scripts/approval-journey/async_answer.py target/release/coop-server.exe apps/web/dist
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile

from queue_resume import Gateway, THREAD, dispatch
from run import HERE, ROOT, _write_node_wrapper, browser_env, running_server, seed


PROMPT = "Prepare a palette for the dashboard"
ANSWERS = {"q0": "Coral", "q1": "Use warm tones\nKeep the border white"}
FOLLOWUP = "Choose a color\nCoral\n\nProvide notes\nUse warm tones\nKeep the border white"


def verify_seed(gateway, db, project):
    (project_id, title, root), = db.execute(
        "SELECT project_id,title,workspace_root FROM projection_projects WHERE deleted_at IS NULL"
    )
    assert (project_id, title) == ("proj_journey", "Journey")
    assert Path(root).samefile(project)
    projection = gateway.snapshot()["projection"]
    thread = projection["thread"]
    assert (thread["id"], thread["projectId"], thread["title"]) == (
        THREAD, project_id, "Journey requests"
    )
    assert thread["providerInstanceId"] == "codex"
    assert thread["runtimeMode"] == "approval-required" and thread["interactionMode"] == "default"
    assert not projection["runs"] and not projection["runtimeRequests"]


def verify_wire(home):
    rows = (home / "turns.jsonl").read_text("utf8").splitlines()
    first, end, second, done = map(json.loads, rows)
    assert first["started"] == "question-turn" and end == {"completed": first["started"]}
    assert second["started"] == "answer-turn" and done == {"completed": second["started"]}
    assert first["threadId"] == second["threadId"] == "palette-thread"
    for turn, expected in ((first, PROMPT), (second, FOLLOWUP)):
        text, = [item["text"] for item in turn["input"] if item["type"] == "text"]
        # The runtime may prepend context to the provider input.
        assert text.endswith(expected) and text.count(expected) == 1, text


def verify_history(projection, db, queued_id):
    first, second = sorted(projection["runs"], key=lambda run: run["ordinal"])
    assert first["id"] != second["id"] == queued_id
    for run in (first, second):
        assert run["threadId"] == THREAD and run["status"] == "completed", run
        assert run["startedAt"] and run["completedAt"]
    request, = projection["runtimeRequests"]
    assert request["kind"] == "user_input" and request["responseCapability"]["type"] == "message"
    assert request["status"] == "resolved" and request["answers"] == ANSWERS
    answer_id = "async-answer:" + request["id"]
    assert (first["userMessageId"], second["userMessageId"]) == ("original", answer_id)

    messages = [m for m in projection["messages"] if m["role"] == "user"]
    assert len(messages) == 2
    assert {m["id"]: m["text"] for m in messages} == {"original": PROMPT, answer_id: FOLLOWUP}
    items = [entry["item"] for entry in projection["visibleTurnItems"]]
    question, = [item for item in items if item["type"] == "user_input_request"]
    assert question["runId"] == first["id"] and question["status"] == "completed"
    assert question["requestId"] == question["questionAnswer"]["requestId"] == request["id"]
    assert question["questionAnswer"]["answers"] == ANSWERS
    answer, = [item for item in items if item.get("messageId") == answer_id]
    assert answer["type"] == "user_message" and answer["runId"] == queued_id
    assert answer["text"] == FOLLOWUP and answer["createdBy"] == "user"

    assert db.execute(
        "SELECT runtime_request_id,status FROM orchestration_v2_projection_runtime_requests "
        "WHERE thread_id=?", (THREAD,)
    ).fetchall() == [(request["id"], "resolved")]
    assert db.execute(
        "SELECT message_id,json_extract(payload_json,'$.runId'),json_extract(payload_json,'$.text') "
        "FROM orchestration_v2_projection_messages WHERE thread_id=? AND message_id LIKE 'async-answer:%'",
        (THREAD,),
    ).fetchall() == [(answer_id, queued_id, FOLLOWUP)]
    assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]


def run(server, dist, sandbox):
    home, project = sandbox / "home", sandbox / "repo"
    home.mkdir()
    project.mkdir()
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node.js 22.13+ required")
    binary = _write_node_wrapper(home, "codex", HERE / "async_answer_peer.mjs", node)
    settings = dict(providerInstances=dict(codex=dict(
        driver="codex", enabled=True, config=dict(binaryPath=str(binary), setupMode="external")
    )))
    with running_server(server, dist, "async-answer", home, settings=settings) as ready:
        address, token, _, env, node = ready
        gateway = Gateway(address, token)
        seed(gateway.url, token, project, "async-answer")
        uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True)) as db:
            verify_seed(gateway, db, project)
            with gateway.socket() as ws:
                dispatch(ws, "message.dispatch", "start", messageId="original", text=PROMPT,
                         createdBy="user", creationSource="web", attachments=[],
                         dispatchMode=dict(type="start_immediately"))
            browser_env(env)
            subprocess.run(
                [node, str(HERE / "async_answer.mjs"), "http://" + address, THREAD, PROMPT],
                cwd=home, env=env, input=token.encode(), timeout=120, check=True,
            )
            verify_wire(home)
            queued_id = (home / "release").read_text("utf8")
            verify_history(gateway.snapshot()["projection"], db, queued_id)
    log = (home / "server.log").read_text("utf8", errors="replace")
    assert "panicked at" not in log and "SQLITE_BUSY" not in log
    print("Async answer passed: one queued reply retained, delivered once and restored in history")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("dist", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    (ROOT / ".tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / ".tmp", prefix="async-answer-") as temp:
        run(args.server.resolve(strict=True), args.dist.resolve(strict=True), Path(temp))
