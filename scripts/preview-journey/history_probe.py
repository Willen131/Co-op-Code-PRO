"""Check actual HTTP work pages and per-thread WS resumes under unrelated writes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import sqlite3
import statistics
import time
from urllib.parse import urlencode
from urllib.request import Request, build_opener, ProxyHandler

import psutil
from websockets.sync.client import connect

from seed_db import THREAD_ID


def record_plans(database):
    statements = {
        "ordinal": "SELECT rowid FROM orchestration_v2_projection_turn_items "
                   "WHERE thread_id=? ORDER BY ordinal DESC LIMIT 75",
        "legacy_sequence": "SELECT MAX(sequence) FROM orchestration_events "
                           "INDEXED BY idx_orchestration_events_agent_stream_sequence "
                           "WHERE application_event_version=2 AND aggregate_kind='thread' AND stream_id=?",
        "thread_sequence": "SELECT MAX(sequence) FROM orchestration_v2_events WHERE thread_id=?",
        "attempts": "SELECT attempt_id, root_node_id, status FROM orchestration_v2_projection_run_attempts "
                    "WHERE thread_id=? AND run_id='run_12' ORDER BY attempt_ordinal",
    }
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        plans = {}
        for name, statement in statements.items():
            plan = [row[3] for row in db.execute("EXPLAIN QUERY PLAN " + statement, (THREAD_ID,))]
            assert any("SEARCH " in line and "INDEX" in line for line in plan), (name, plan)
            plans[name] = plan
        return plans


def exercise(port, token, pid, database, output):
    origin = f"127.0.0.1:{port}"
    headers = {"Authorization": "Bearer " + token}
    process = psutil.Process(pid)

    def sample():
        memory = process.memory_info()
        handles = process.num_handles() if hasattr(process, "num_handles") else process.num_fds()
        return dict(handles=handles, privateBytes=getattr(memory, "private", memory.rss),
                    cpuSeconds=sum(process.cpu_times()[:2]))

    def request(path):
        url = f"http://{origin}/api/orchestration/threads/{THREAD_ID}/{path}"
        with build_opener(ProxyHandler({})).open(Request(url, headers=headers), timeout=15) as response:
            return json.load(response)

    def socket():
        return connect(f"ws://{origin}/ws?orchestrationProtocol=2&quietLocal=1",
                       additional_headers=headers, proxy=None, open_timeout=10, close_timeout=2)

    def update(payload):
        with socket() as ws:
            ws.send(json.dumps(dict(_tag="Request", id=payload["commandId"],
                                    tag="orchestration.dispatchCommand", headers=[], payload=payload)))
            frame = json.loads(ws.recv(timeout=15))
            assert frame["requestId"] == payload["commandId"] and frame["exit"]["_tag"] == "Success", frame

    def read_pages():
        snapshot = request("bounded?deferWork=1&dedupeBodies=1")
        items = snapshot["projection"]["visibleTurnItems"]
        anchors = [row for row in items if "deferredWork" in row["item"]]
        assert len(anchors) == 1
        group = anchors[0]["item"]["deferredWork"]
        assert group["itemCount"] == 210 and snapshot["hasMoreHistory"]
        assert any(row["item"]["status"] == "failed" for row in items)
        cursor = group["cursor"]
        pages, ids = [], []
        while cursor:
            page = request("history?" + urlencode(dict(view="work", throughEntryId=anchors[0]["sourceItemId"],
                                                      cursor=cursor, deferWork=1)))
            assert 0 < len(page["items"]) <= 75 and len(pages) < 3
            pages.append(len(page["items"]))
            ids = [row["sourceItemId"] for row in page["items"]] + ids
            cursor = page["nextCursor"]
            assert bool(cursor) == page["hasMoreHistory"]
        assert ids == [f"ti_bulk_{i:03d}" for i in range(1, 211)]
        earlier = request("history?cursor=" + snapshot["historyCursor"] + "&deferWork=1")
        assert any(row["item"].get("text", "").startswith("Early user prompt 01") for row in earlier["items"])
        return pages

    snapshot = request("bounded?deferWork=1")
    sequence, log_id = snapshot["snapshotSequence"], snapshot["eventLogId"]
    assert isinstance(log_id, str) and log_id
    update(dict(type="thread.create", threadId="thr_other", commandId="other", projectId="proj_preview",
                title="Other", modelSelection=dict(instanceId="codex", model="gpt-6-astra"),
                providerInstanceId="codex", runtimeMode="full-access", interactionMode="default"))

    def resume(index):
        with socket() as ws:
            start = time.perf_counter()
            ws.send(json.dumps(dict(_tag="Request", id=str(index), tag="orchestration.subscribeThread",
                                    headers=[], payload=dict(threadId=THREAD_ID, afterSequence=sequence, eventLogId=log_id,
                                    requestCompletionMarker=True, acceptDeferredWork=True, acceptBoundedSnapshot=True))))
            frame = json.loads(ws.recv(timeout=10))
            assert frame["requestId"] == str(index) and frame["_tag"] == "Chunk"
            marker, = frame["values"]
            assert isinstance(marker["sequence"], int) and marker["sequence"] > sequence
            assert marker == {"kind": "synchronized", "eventLogId": log_id, "sequence": marker["sequence"]}
            return round((time.perf_counter() - start) * 1000, 3)

    pages = read_pages()
    latencies, samples = [], [sample()]
    with ThreadPoolExecutor(max_workers=6) as pool:
        for batch in range(5):
            pending = []
            for i in range(18):
                if i < 12:
                    index = 12 * batch + i
                    pending.append(pool.submit(update, dict(type="thread.metadata.update",
                                   commandId=f"rename{index}", threadId="thr_other", title=f"Other {index}")))
                if i < 10:
                    pending.append(pool.submit(read_pages))
                pending.append(pool.submit(resume, 18 * batch + i))
            for future in pending:
                result = future.result()
                if isinstance(result, float):
                    latencies.append(result)
                elif result is not None:
                    assert result == pages
            samples.append(sample())
    assert len(latencies) == 90 and process.is_running()
    time.sleep(2)
    before = sample()
    time.sleep(5)
    after = sample()
    report = dict(pages=pages, traversals=50, unrelatedWrites=60, resumeCount=len(latencies),
                  p50Ms=statistics.median(latencies), p95Ms=sorted(latencies)[85], maxMs=max(latencies),
                  idleCpuSecondsOver5s=after["cpuSeconds"]-before["cpuSeconds"],
                  resources=samples+[before, after], plans=record_plans(database))
    output.write_text(json.dumps(report, indent=2), encoding="utf8")
    print("History probe:", pages, "resume p95 ms", report["p95Ms"], flush=True)
