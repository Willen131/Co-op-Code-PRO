"""Real bounded snapshots, delegated wakes, queue editing, and cursor replay.

python -B scripts/approval-journey/queue_resume.py --server target/release/coop-server.exe
"""
import argparse
from base64 import b64decode
from contextlib import closing
from http.client import HTTPConnection
import json
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from websockets.sync.client import connect

from run import HERE, ROOT, _write_node_wrapper, browser_env, request, running_server, seed


THREAD = "thr_journey"
TITLE = "Queue journey"
PROMPT = "Keep the original user prompt"
EDITED = "The edited user prompt"
BOUNDED = f"/api/orchestration/threads/{THREAD}/bounded"
SHELL = "/api/orchestration/shell"
PNG = b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)
IMAGE = dict(type="image", name="queue.png", mimeType="image/png", sizeBytes=len(PNG))


class Gateway:
    def __init__(self, address, token):
        self.address = address
        self.url = f"ws://{address}/ws?orchestrationProtocol=2"
        self.headers = {"Authorization": f"Bearer {token}"}

    def socket(self):
        return connect(self.url, additional_headers=self.headers, proxy=None,
                       open_timeout=8, close_timeout=3, max_size=4 * 1024 * 1024)

    def snapshot(self, path=BOUNDED, **params):
        if params:
            path += "?" + urlencode(params)
        with closing(HTTPConnection(self.address, timeout=15)) as http:
            http.request("GET", path, headers=self.headers)
            response = http.getresponse()
            assert response.status == 200, response.status
            return json.loads(response.read())

    def upload(self):
        with self.socket() as ws:
            upload = request(ws, "attachments.createUploadUrl", **IMAGE)
        path = upload["relativeUrl"]
        assert path.startswith("/api/attachments/upload/")
        with closing(HTTPConnection(self.address, timeout=15)) as http:
            http.request("POST", path, PNG, {"Content-Type": "image/png"})
            response = http.getresponse()
            assert response.status == 204, response.status
        return upload["attachmentId"]

    def resume(self, scope, base, *, mismatch=False, **options):
        log_id = base["eventLogId"]
        assert isinstance(log_id, str) and log_id
        payload = dict(afterSequence=base["snapshotSequence"], requestCompletionMarker=True,
                       eventLogId="different-log" if mismatch else log_id, **options)
        if scope == "Thread":
            payload.update(threadId=THREAD, acceptBoundedSnapshot=True)
        tag = "orchestration.subscribe" + scope
        frames = []
        with self.socket() as ws:
            ws.send(json.dumps(dict(_tag="Request", id="probe", tag=tag, payload=payload, headers=[])))
            while len(frames) <= 128:
                frame = json.loads(ws.recv(timeout=15))
                assert frame["_tag"] == "Chunk" and frame["requestId"] == "probe", frame
                ws.send(json.dumps(dict(_tag="Ack", requestId="probe")))
                item, = frame["values"]
                if item["kind"] == "synchronized":
                    assert item["eventLogId"] == log_id
                    assert item["sequence"] >= payload["afterSequence"]
                    return frames, item["sequence"]
                frames.append(item)
        raise AssertionError("No synchronization marker within the replay budget")


def dispatch(ws, kind, key, **fields):
    return request(ws, "orchestration.dispatchCommand", threadId=THREAD, type=kind,
                   commandId=key, **fields)


def enqueue(ws, key, text, **fields):
    return dispatch(ws, "message.dispatch", key, messageId=key, text=text, createdBy="user",
                    creationSource="web", dispatchMode=dict(type="queue_after_active"), **fields)


def verify_resume(gateway):
    thread = gateway.snapshot()
    shell = gateway.snapshot(SHELL)
    seq = shell["snapshotSequence"]
    identity = shell["eventLogId"]
    assert thread["eventLogId"] == identity and thread["snapshotSequence"] == seq
    assert gateway.snapshot(SHELL, resumeFrom=seq, eventLogId=identity) == {"resumable": True}
    assert gateway.snapshot(SHELL, resumeFrom=seq, eventLogId="different-log")["eventLogId"] == identity
    for scope, base in [("Thread", thread), ("Shell", shell)]:
        assert gateway.resume(scope, base) == ([], seq)
        (replacement,), high = gateway.resume(scope, base, mismatch=True)
        assert replacement["kind"] == "snapshot" and high == seq
        snapshot = replacement["snapshot"] if scope == "Shell" else replacement
        assert snapshot["eventLogId"] == identity and snapshot["snapshotSequence"] == seq
    with gateway.socket() as ws:
        new = dispatch(ws, "thread.metadata.update", "rename", title=TITLE)["sequence"]
    (change,), high = gateway.resume("Shell", shell)
    assert change["kind"] == "thread.updated" and change["thread"]["id"] == THREAD
    assert change["thread"]["title"] == TITLE and change["sequence"] == high == new > seq
    (event,), high = gateway.resume("Thread", thread)
    assert event["kind"] == "event" and event["event"]["payload"]["title"] == TITLE
    assert event["sequence"] == high == new
    print("Thread and shell: equal cursors, mismatched logs, one-event replay verified", flush=True)
    return gateway.snapshot()


def wait_for_wakes(db):
    deadline = time.monotonic() + 45
    while True:
        workers = dict(db.execute(
            "SELECT status, child_thread_id FROM orchestration_v2_projection_subagents "
            "WHERE thread_id=? AND origin='app_owned'", (THREAD,)))
        queued = db.execute(
            "SELECT count(*) FROM orchestration_v2_projection_runs WHERE thread_id=? AND status='queued'",
            (THREAD,)).fetchone()[0]
        if queued == 2 and set(workers) == {"completed", "waiting"}:
            break
        if time.monotonic() >= deadline:
            raise TimeoutError(("Expected two automatic deliveries", workers, queued))
        time.sleep(0.05)
    assert len(set(workers.values())) == 2
    assert db.execute(
        "SELECT kind FROM orchestration_v2_projection_runtime_requests "
        "WHERE thread_id=? AND status='pending'", (workers["waiting"],)).fetchall() == [("user_input",)]
    count = db.execute(
        "SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=? "
        "AND type='assistant_message'", (THREAD,)).fetchone()[0]
    assert count == 96, count
    return workers


def verify_filtered_shell(gateway, before, workers):
    visible = {THREAD, workers["waiting"]}
    current = gateway.snapshot(SHELL, omitIdleSubagents=1, omitOlderSettled=1)
    assert {t["id"] for t in current["threads"]} == visible
    assert current["olderSettled"]["counts"] == []
    frames, high = gateway.resume("Shell", before, omitIdleSubagents=True, omitOlderSettled=True)
    assert high >= current["snapshotSequence"] and frames
    if frames[0]["kind"] == "snapshot":
        assert len(frames) == 1
        assert {t["id"] for t in frames[0]["snapshot"]["threads"]} == visible
    else:
        # An omitted idle child is still live. It must never receive a deletion tombstone.
        assert {f["kind"] for f in frames} == {"thread.updated"}
        assert {f["thread"]["id"] for f in frames} == visible
    family = gateway.snapshot(SHELL)
    assert {t["id"] for t in family["threads"]} == visible | {workers["completed"]}


def queue_with_image(gateway):
    attachment = gateway.upload()
    context = dict(version=1, records=[dict(
        version=1, contextId="ctx-image", kind="image", label=IMAGE["name"],
        attachmentId=attachment, name=IMAGE["name"], mimeType=IMAGE["mimeType"], sizeBytes=len(PNG),
    )])
    base = gateway.snapshot()
    with gateway.socket() as ws:
        receipt = enqueue(ws, "ordinary", PROMPT, attachments=[dict(IMAGE, id=attachment)], context=context)
    frames, high = gateway.resume("Thread", base)
    assert len(frames) == 3 and [f["kind"] for f in frames] == ["event"] * 3
    assert [f["event"]["type"] for f in frames] == ["run.created", "message.updated", "turn-item.updated"]
    positions = [f["sequence"] for f in frames]
    assert base["snapshotSequence"] < positions[0] < positions[1] < positions[2] == receipt["sequence"]
    assert high == positions[-1]
    message = frames[1]["event"]["payload"]
    assert message["text"] == PROMPT and message["id"] == "ordinary"
    image, = message["attachments"]
    assert image["id"] != attachment and image == dict(IMAGE, id=image["id"])
    context["records"][0]["attachmentId"] = image["id"]
    assert message["context"] == context
    return message


def check_snapshot(snapshot, workers, ordinary, compact):
    projection = snapshot["projection"]
    items = [row["item"] for row in projection["visibleTurnItems"]]
    assert snapshot["hasMoreHistory"] and snapshot["historyCursor"] and len(items) == 75
    assert len(projection["turnItems"]) == (0 if compact else 75)
    assert not any(item["type"] == "user_message" for item in items)
    if compact:
        assert snapshot["turnItemsOmitLocalVisible"]
        assert any(item.get("textOmitted") and item["text"] == "" for item in items)
    messages = {m["id"]: m for m in projection["messages"]}
    assert len(messages) == len(projection["messages"])
    runs = projection["runs"]
    active, = [r for r in runs if r["status"] in ("running", "waiting")]
    assert messages[active["userMessageId"]]["text"] == "queue-parent-start"
    queued = [messages[r["userMessageId"]] for r in runs if r["status"] == "queued"]
    assert len(queued) == 3, [m["id"] for m in queued]
    question, = [m for m in queued if "notification" in m]
    completion, = [m for m in queued if "delegatedCompletion" in m]
    assert question["notification"]["source"]["childThreadId"] == workers["waiting"]
    assert "Private child question" not in question["text"]
    assert completion["delegatedCompletion"]["parentRunId"] == active["id"]
    assert workers["completed"] in completion["text"]
    user, = [m for m in queued if m["id"] == "ordinary"]
    for key in ("text", "attachments", "context", "runId"):
        assert user[key] == ordinary[key], key
    assert len({m["runId"] for m in queued}) == 3
    return [question["runId"], completion["runId"]]


def verify_guards(gateway, protected):
    for i, run_id in enumerate(protected):
        with gateway.socket() as ws:
            try:
                dispatch(ws, "queued-run.cancel", f"reject-{i}", runId=run_id)
            except RuntimeError as error:
                response, = error.args
                assert response["exit"]["_tag"] == "Failure"
                assert "automatic delivery cannot be changed" in str(response), response
            else:
                raise AssertionError(f"Automatic delivery was cancelled: {run_id}")


def verify_byte_limit(gateway, db):
    base = gateway.snapshot()
    with gateway.socket() as ws:
        for i in range(6):
            enqueue(ws, f"large-{i}", "x" * (96 * 1024), attachments=[])
    rows, size = db.execute(
        "SELECT count(*),sum(length(CAST(payload_json AS blob))) FROM orchestration_events "
        "WHERE stream_id=? AND sequence>?", (THREAD, base["snapshotSequence"])).fetchone()
    assert 0 < rows < 128 and size > 1024 * 1024, (rows, size)
    (frame,), high = gateway.resume("Thread", base)
    assert frame["kind"] == "snapshot" and frame["snapshotSequence"] == high
    assert len([r for r in frame["projection"]["runs"] if r["status"] == "queued"]) == 8
    print(f"Byte limit: {rows} events, {size} bytes forced a fresh snapshot", flush=True)


def exercise(gateway, db, browser):
    before = verify_resume(gateway)
    with gateway.socket() as ws:
        dispatch(ws, "message.dispatch", "start", messageId="active", text="queue-parent-start",
                 createdBy="user", creationSource="web", attachments=[],
                 dispatchMode=dict(type="start_immediately"))
    workers = wait_for_wakes(db)
    verify_filtered_shell(gateway, before, workers)
    (frame,), high = gateway.resume("Thread", before)
    assert high - before["snapshotSequence"] > 128
    assert frame["kind"] == "snapshot" and frame["snapshotSequence"] == high
    ordinary = queue_with_image(gateway)
    protected = check_snapshot(gateway.snapshot(), workers, ordinary, False)
    compact = gateway.snapshot(compactTurnItems=1, dedupeBodies=1)
    assert check_snapshot(compact, workers, ordinary, True) == protected
    verify_guards(gateway, protected)
    print("96 assistant items, 75 visible, 3 queued, 2 protected automatic deliveries", flush=True)
    browser()
    assert check_snapshot(gateway.snapshot(), workers, dict(ordinary, text=EDITED), False) == protected
    with gateway.socket() as ws:
        dispatch(ws, "queued-run.cancel", "cancel-ordinary", runId=ordinary["runId"])
    assert db.execute("SELECT status FROM orchestration_v2_projection_runs WHERE run_id=?",
                      (ordinary["runId"],)).fetchone() == ("cancelled",)
    verify_byte_limit(gateway, db)
    with gateway.socket() as ws:
        dispatch(ws, "thread.delete", "delete", delegatedThreadIds=list(workers.values()))
    assert db.execute("SELECT count(*) FROM orchestration_v2_projection_runs").fetchone() == (0,)
    assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]


def run(server, dist, sandbox):
    home, project = sandbox / "home", sandbox / "repo"
    home.mkdir()
    project.mkdir()
    with running_server(server, dist, "queue-resume", home) as (address, token, _, env, node):
        # Keep the real external-provider setting. Publish this fixture before the first turn.
        wrapper = _write_node_wrapper(home, "queue-codex", HERE / "queue_codex.mjs", node)
        wrapper.replace(home / ("codex" + wrapper.suffix))
        gateway = Gateway(address, token)
        seed(gateway.url, token, project, "queue-resume")
        browser_env(env)

        def browser():
            subprocess.run([node, str(HERE / "queue_browser.mjs"), "http://" + address,
                            TITLE, PROMPT, EDITED], cwd=home, env=env, input=token.encode(),
                           check=True, timeout=120)

        uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True)) as db:
            exercise(gateway, db, browser)
    log = (home / "server.log").read_text("utf8", errors="replace")
    assert "panicked at" not in log and "SQLITE_BUSY" not in log
    print("Queue and resume journey passed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", required=True, type=Path)
    parser.add_argument("--dist", type=Path, default=ROOT / "apps/web/dist")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    (ROOT / ".tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / ".tmp", prefix="queue-resume-") as temp:
        run(args.server.resolve(strict=True), args.dist.resolve(strict=True), Path(temp))
