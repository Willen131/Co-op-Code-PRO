"""Verify live command output over WS, then restart the server to exercise a cold read."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import tempfile
import time

from websockets.sync.client import connect

from run import ROOT, request, running_server, seed


def subscribe(ws, item, stream):
    ws.send(json.dumps(dict(_tag="Request", id=stream, tag="orchestration.subscribeCommandOutput",
                            payload=dict(threadId="thr_journey", itemId=item), headers=[])))


def chunk(ws, stream):
    frame = json.loads(ws.recv(timeout=15))
    assert frame["requestId"] == stream and frame["_tag"] == "Chunk", frame
    value, = frame["values"]
    ws.send(json.dumps(dict(_tag="Ack", requestId=stream)))
    assert value["truncated"] is False
    return value


def expect_exit(ws, stream, status):
    frame = json.loads(ws.recv(timeout=15))
    assert frame["_tag"] == "Exit" and frame["requestId"] == stream, frame
    assert frame["exit"]["_tag"] == status, frame


def live(ws, db, home):
    request(ws, "orchestration.dispatchCommand", type="message.dispatch", commandId="start",
            threadId="thr_journey", messageId="m", text="Output journey", createdBy="user",
            creationSource="web", attachments=[], dispatchMode=dict(type="start_immediately"))
    deadline = time.monotonic() + 20
    sql = ("SELECT turn_item_id, payload_json FROM orchestration_v2_projection_turn_items "
           "WHERE thread_id='thr_journey' AND type='command_execution'")
    while not (row := db.execute(sql).fetchone()):
        if time.monotonic() >= deadline:
            raise TimeoutError("No live command")
        time.sleep(0.02)
    item = row[0]
    subscribe(ws, item, "hot")
    assert chunk(ws, "hot") == dict(kind="replace", running=True, text="", truncated=False)
    (home / "append").touch()
    expected = "".join(f"line-{n}\n" for n in range(128))
    received = ""
    while received != expected:
        part = chunk(ws, "hot")
        assert part["kind"] == "append" and part["running"] and part["text"], part
        received += part["text"]
        assert expected.startswith(received)
    (home / "overflow").touch()
    expected += "z" * 16385
    assert chunk(ws, "hot") == dict(kind="replace", running=True, text=expected, truncated=False)
    (home / "finish").touch()
    terminal = chunk(ws, "hot")
    assert terminal == dict(kind="replace", running=False, text=expected, truncated=False)
    expect_exit(ws, "hot", "Success")
    assert json.loads(db.execute(sql).fetchone()[1])["output"] == expected
    return item, terminal


def exercise(server, home):
    workspace = home / "repo"
    workspace.mkdir()
    for phase in ("live", "cold"):
        with running_server(server, ROOT / "apps/web/dist", "command-output", home,
                            restart=phase == "cold") as (addr, token, *_):
            url = f"ws://{addr}/ws?orchestrationProtocol=2"
            if phase == "live":
                seed(url, token, workspace, "command-output")
            with connect(url, additional_headers={"Authorization": f"Bearer {token}"}, proxy=None) as ws:
                if phase == "live":
                    uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
                    with closing(sqlite3.connect(uri, uri=True)) as db:
                        item, terminal = live(ws, db, home)
                    print("128 appends, overflow replace, terminal and SQLite agree", flush=True)
                    continue
                subscribe(ws, item, "cold")
                assert chunk(ws, "cold") == terminal
                expect_exit(ws, "cold", "Success")
                request(ws, "orchestration.dispatchCommand", type="thread.delete",
                        commandId="delete", threadId="thr_journey")
                subscribe(ws, item, "deleted")
                expect_exit(ws, "deleted", "Failure")
                print("Cold restart, historical snapshot and deletion verified", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    (ROOT / ".tmp").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=ROOT / ".tmp", prefix="command-output-") as temp:
        exercise(args.server.resolve(strict=True), Path(temp))
