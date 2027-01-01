"""Exercise paired mobile sessions and incremental reconnects against coop-server.

Requires Python websockets and cryptography. All TCP connections use loopback.
The desktop restores a mapping from an isolated home. Forwarding headers simulate
a tailnet proxy, LAN gateway and SSH forwarding without running those services.
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import secrets
import sqlite3
import tempfile
from urllib.parse import urlencode

from websockets.exceptions import ConnectionClosed, InvalidStatus

from mobile_gateway import EXCHANGE, FORWARDED, ORIGIN, Phone, TICKET, gateway, proof
from run import ROOT, request, seed

SHELL = "/api/orchestration/shell"
THREAD = "thr_journey"


def denied(ws, tag, **payload):
    rid = secrets.token_hex(8)
    ws.send(json.dumps(dict(_tag="Request", id=rid, tag=tag, payload=payload, headers=[])))
    frame = json.loads(ws.recv(timeout=5))
    assert frame["requestId"] == rid and frame["exit"]["_tag"] == "Failure", tag
    error = frame["exit"]["cause"][0]["error"]
    assert error["_tag"] == "EnvironmentAuthorizationError", (tag, error)


def check_skills(desktop, phone, skill):
    base = dict(instanceId="codex")
    detail = dict(**base, skillPath=str(skill))
    bundle = dict(**detail, relativePath="guide.md")
    with desktop.socket() as ws:
        rows = request(ws, "provider.skills.list", **base)["skills"]
        entry = next(row for row in rows if row["name"] == "review")
        assert Path(entry["path"]) == skill and "private-marker" in entry["description"]
        assert "private-body" in request(ws, "provider.skills.detail", **detail)["rawContent"]
        assert request(ws, "provider.skills.readBundledFile", **bundle)["content"] == "private-guide"
    with phone.socket() as ws:
        catalog = request(ws, "provider.skills.list", **base)
        assert "private-" not in json.dumps(catalog)
        row, = catalog["skills"]
        assert row["name"] == "review" and row["enabled"]
        assert row["key"] == row["path"] and row["key"].startswith("mobile-skill-")
        assert all(row[k] is False for k in ("canReveal", "canToggle", "canTrash", "manageable"))
        for key, value in row.items():
            if isinstance(value, str) and key != "lastUsedAt":
                assert not set(value).intersection("/\\:"), key
        denied(ws, "provider.skills.list", **base, cwd=str(skill.parent))
        denied(ws, "provider.skills.detail", **detail)
        denied(ws, "provider.skills.readBundledFile", **bundle)
        denied(ws, "projects.readFile", cwd=str(skill.parent), relativePath="guide.md")
        denied(ws, "filesystem.browse", directoryPath=str(skill.parent))
        denied(ws, "terminal.open", threadId=THREAD, cwd=str(skill.parent))
        denied(ws, "shell.openInEditor", path=str(skill))
        denied(ws, "server.deleteThreadWithScratchFolder", threadId=THREAD)
        denied(ws, "server.updateSettings", patch={"projectSettingsOverrides": {}})
        denied(ws, "assets.createUrl", resource={"_tag": "media-file", "threadId": THREAD,
                                                  "path": str(skill)})
    phone.http("/api/auth/pairing-token", {}, status=403)
    print("PASS desktop detail/bundle, redacted phone catalog and denied host operations")


def frames(open_ws, stream, cursor):
    payload = dict(requestCompletionMarker=True, **cursor)
    if stream == "Thread":
        payload["threadId"] = THREAD
    with open_ws() as ws:
        ws.send(json.dumps(dict(_tag="Request", id="resume", headers=[],
                                tag="orchestration.subscribe" + stream, payload=payload)))
        result = []
        for _ in range(8):
            frame = json.loads(ws.recv(timeout=5))
            assert frame["requestId"] == "resume" and frame["_tag"] == "Chunk", frame
            result.extend(frame["values"])
            if result[-1]["kind"] == "synchronized":
                return result
        raise AssertionError("No completion marker")


def reconnect(desktop, label, http, open_ws):
    initial = http(SHELL)
    log_id = initial["eventLogId"]
    cursor = dict(eventLogId=log_id, afterSequence=initial["snapshotSequence"])
    assert log_id
    for stream in ("Shell", "Thread"):
        assert frames(open_ws, stream, cursor) == [
            dict(kind="synchronized", eventLogId=log_id, sequence=cursor["afterSequence"])]
    title = f"while disconnected {label}"
    with desktop.socket() as ws:
        changed = request(ws, "orchestration.dispatchCommand", type="thread.metadata.update",
                          commandId=secrets.token_hex(8), threadId=THREAD, title=title)
    high = changed["sequence"]
    assert high > cursor["afterSequence"]
    marker = dict(kind="synchronized", eventLogId=log_id, sequence=high)
    query = urlencode(dict(eventLogId=log_id, resumeFrom=cursor["afterSequence"]))
    assert http(f"{SHELL}?{query}") == {"resumable": True}
    for stream in ("Shell", "Thread"):
        delta, synced = frames(open_ws, stream, cursor)
        assert synced == marker and delta["sequence"] == high
        if stream == "Thread":
            assert delta["kind"] == "event" and delta["event"]["payload"]["title"] == title
        else:
            assert delta["thread"]["id"] == THREAD and delta["thread"]["title"] == title
        snapshot, synced = frames(open_ws, stream, dict(eventLogId="foreign", afterSequence=high))
        assert snapshot["kind"] == "snapshot" and synced == marker
        snap = snapshot if stream == "Thread" else snapshot["snapshot"]
        assert snap["eventLogId"] == log_id
    fallback = http(f"{SHELL}?eventLogId=foreign&resumeFrom={high}")
    assert fallback["eventLogId"] == log_id and fallback["snapshotSequence"] == high
    print(f"PASS {label} HTTP/WS shell+thread resume {cursor['afterSequence']}->{high}, foreign fallback")


def rejected(open_ws, status):
    try:
        with open_ws():
            raise AssertionError("Unexpected WebSocket upgrade")
    except InvalidStatus as error:
        assert error.response.status_code == status


def check_routes(desktop, phone, workspace):
    mobile_files = "/api/mobile/files"
    root, = phone.http(mobile_files, dict(action="roots"))["entries"]
    assert root["directory"] and Path(root["name"]).samefile(workspace)
    invalid_login = {**FORWARDED, "Tailscale-User-Login": "other@example.invalid",
                     "Authorization": "DPoP " + phone.token,
                     "DPoP": proof(phone.key, "POST", mobile_files, phone.token)}
    desktop.http(mobile_files, dict(action="roots"), invalid_login, 403)
    reconnect(desktop, "tailnet", phone.http, phone.socket)
    # The direct LAN authority is deliberately forbidden on a loopback-only bind.
    lan = f"192.168.1.9:{desktop.port}"
    direct = {**desktop.admin, "Host": lan, "Origin": "http://" + lan}
    desktop.http(SHELL, headers=direct, status=403)
    rejected(lambda: desktop.socket(direct), 403)
    for label, headers in [
        ("LAN proxy", {**desktop.admin, "X-Forwarded-Host": lan, "X-Forwarded-Proto": "http"}),
        ("SSH tunnel", {**desktop.admin, "Host": "localhost:34567"}),
    ]:
        reconnect(desktop, label, lambda path: desktop.http(path, headers=headers),
                  lambda: desktop.socket(headers))


def closed(ws):
    try:
        ws.recv(timeout=5)
    except ConnectionClosed as error:
        assert error.rcvd is not None
        return
    raise AssertionError("Revoked device still connected")


def check_revocation(desktop, phone):
    # Keyless browser sessions have no shared device identity.
    one, two = [desktop.http(EXCHANGE, dict(credential=desktop.credential()), FORWARDED)
                for _ in range(2)]
    devices = desktop.command("revoke", sessionId=one["sessionId"])["devices"]
    assert {v["sessionId"] for v in devices} == {phone.sid, two["sessionId"]}
    desktop.command("revoke", sessionId=two["sessionId"])
    other = Phone(desktop)
    logged_out = Phone(desktop, phone.key)
    assert logged_out.http("/api/auth/logout", {})["revoked"]
    logged_out.http(TICKET, {}, status=401)
    phone.http(TICKET, {})
    # A non-mobile client on the same key must survive mobile-only removal.
    code = desktop.http("/api/auth/pairing-token", {})["credential"]
    client = phone.exchange(code)
    assert client["subject"] == "paired-client"
    sibling = Phone(desktop, phone.key)
    unused_ticket = sibling.http(TICKET, {})["ticket"]
    with phone.socket() as first, sibling.socket() as second, other.socket() as live:
        devices = desktop.command("revoke", sessionId=client["sessionId"])["devices"]
        assert {v["sessionId"] for v in devices} == {phone.sid, sibling.sid, other.sid}
        devices = desktop.command("revoke", sessionId=phone.sid)["devices"]
        assert [v["sessionId"] for v in devices] == [other.sid], devices
        closed(first)
        closed(second)
        rejected(lambda: sibling.socket(unused_ticket), 401)
        for session in (phone, sibling):
            session.http(TICKET, {}, status=401)
        request(live, "provider.skills.list", instanceId="codex")
        headers = {**FORWARDED, "Authorization": "DPoP " + client["token"],
                   "DPoP": proof(phone.key, "POST", TICKET, client["token"])}
        assert desktop.http(TICKET, {}, headers)["jktBound"]
        third = Phone(desktop, other.key)
        assert desktop.http("/api/auth/clients/revoke", dict(id=third.sid))["revoked"]
        closed(live)
        for session in (other, third):
            session.http(TICKET, {}, status=401)
    last = Phone(desktop)
    pending = desktop.credential()
    assert desktop.command("revokeAll")["devices"] == []
    last.http(TICKET, {}, status=401)
    last.exchange(pending, status=401)
    print("PASS logout, mobile and client device revocation, sibling sockets, unrelated grants, revokeAll")


def check_legacy_wake(server, home):
    workspace = home / "project"
    workspace.mkdir()
    with gateway(server, home) as desktop:
        seed(f"ws://{desktop.address}/ws?orchestrationProtocol=2", desktop.token, workspace, "D")

    # Populate a stopped fixture without spawning a real provider.
    path = home / "userdata/statev2.sqlite"
    now = "2026-12-01T00:00:00Z"
    task = dict(id="child", threadId=THREAD, parentNodeId="parent", driver="codex",
                providerInstanceId="codex", origin="app_owned", status="completed",
                completionWake="never", prompt="test", startedAt=now, updatedAt=now)
    item = dict(id="item", threadId=THREAD, type="subagent", subagentId="child",
                ordinal=1, status="completed", startedAt=now, updatedAt=now)
    with closing(sqlite3.connect(path)) as db, db:
        db.execute("""INSERT INTO orchestration_v2_projection_subagents
            (subagent_id,thread_id,parent_node_id,provider,origin,status,started_at,updated_at,payload_json)
            VALUES ('child',?,'parent','codex','app_owned','completed',?,?,?)""",
                   (THREAD, now, now, json.dumps(task)))
        db.execute("""INSERT INTO orchestration_v2_projection_turn_items
            (turn_item_id,thread_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('item',?,1,'subagent','completed',?,?)""", (THREAD, now, json.dumps(item)))

    def verify(payload, mobile):
        row, = payload["subagents"]
        assert row["id"] == "child"
        if mobile:
            assert "completionWake" not in row
        else:
            assert row["completionWake"] == "never"

    with gateway(server, home, restart=True) as desktop:
        phone = Phone(desktop)
        base = f"/api/orchestration/threads/{THREAD}"
        for client in (phone, desktop):
            mobile = client is phone
            verify(client.http(base + "/bounded")["projection"], mobile)
            page = client.http(base + "/history?view=activity")
            assert "view" not in page and "newerCursor" not in page
            verify(page, mobile)
            for bounded in (False, True):
                snap, marker = frames(client.socket, "Thread", dict(acceptBoundedSnapshot=bounded))
                assert marker["kind"] == "synchronized"
                verify(snap["projection"], mobile)
            with client.socket() as ws:
                verify(request(ws, "orchestration.getThreadProjection", threadId=THREAD), mobile)
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        persisted, = db.execute("""SELECT json_extract(payload_json,'$.completionWake')
            FROM orchestration_v2_projection_subagents WHERE subagent_id='child'""").fetchone()
        assert persisted == "never"
    print("PASS legacy mobile HTTP bounded/history and WS snapshots, desktop and database unchanged")


def exercise(server, home):
    workspace = home / "project"
    workspace.mkdir()
    skill = home / ".codex/skills/review/SKILL.md"
    skill.parent.mkdir(parents=True)
    skill.write_text("---\nname: review\ndescription: See /private-marker\n---\nprivate-body",
                     encoding="utf-8")
    skill.with_name("guide.md").write_text("private-guide", encoding="utf-8")
    with gateway(server, home) as desktop:
        status = desktop.command("status")
        assert status["enabled"] and status["origin"] == ORIGIN
        phone = Phone(desktop)
        assert phone.http("/api/mobile/files", dict(action="roots"))["entries"] == []
        seed(f"ws://{desktop.address}/ws?orchestrationProtocol=2", desktop.token, workspace, "D")
        check_routes(desktop, phone, workspace)
        check_skills(desktop, phone, skill)
        check_revocation(desktop, phone)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--home-dir", type=Path, default=ROOT / ".tmp/mobile")
    args = parser.parse_args()
    if not __debug__ or not args.home_dir.resolve().is_relative_to(ROOT / ".tmp"):
        parser.error("Use assertions and a workspace .tmp directory")
    args.home_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.home_dir, prefix="journey-") as folder:
        exercise(args.server.resolve(strict=True), Path(folder))
    with tempfile.TemporaryDirectory(dir=args.home_dir, prefix="legacy-wake-") as folder:
        check_legacy_wake(args.server.resolve(strict=True), Path(folder))
