"""Seed realistic multi-turn chat, 210+ completed tools, failed group, and active todo_list into SQLite."""

from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import sqlite3

THREAD_ID = "thr_preview_journey"
PROVIDER = "codex"
MODEL = {"instanceId": PROVIDER, "model": "gpt-6-astra"}
_BASE_TIME = datetime.now(timezone.utc) - timedelta(minutes=10)


def _ts(sec: int) -> str:
    return (_BASE_TIME + timedelta(seconds=sec)).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _base_item(item_id: str, run_id: str, node_id: str, ordinal: int, status: str, stamp: str, item_type: str):
    return {
        "id": item_id, "threadId": THREAD_ID, "runId": run_id, "nodeId": node_id,
        "providerThreadId": None, "providerTurnId": None, "nativeItemRef": None,
        "parentItemId": None, "ordinal": ordinal, "status": status, "title": None,
        "startedAt": stamp, "completedAt": None if status == "running" else stamp,
        "updatedAt": stamp, "type": item_type,
    }


def _final_markdown(paths: dict[str, str]) -> str:
    return "\n".join([
        "Preview acceptance targets ready (`PREVIEW_FINAL_TURN_READY`):",
        "",
        "- Workspace line/col: [service.ts:42:7](src/alpha/service.ts:42:7)",
        "- Workspace directory: [docs/nested](docs/nested)",
        f"- Host regular file: [host-regular.txt](<{paths['hostRegular']}>)",
        f"- Host hardlink: [host-hardlink.txt](<{paths['hostHardlink']}>)",
        f"- Host folder: [host-folder](<{paths['hostFolder']}>)",
        "- Archive zip: [sample.zip](artifacts/sample.zip)",
        "- Image png: [sample.png](artifacts/sample.png)",
        "- Document pdf: [sample.pdf](artifacts/sample.pdf)",
        "- Large text >1MB: [large.log](artifacts/large.log)",
        "- Binary bundle: [release.bundle](artifacts/release.bundle)",
    ])


def seed_sqlite(db_path: Path, paths: dict[str, str]) -> dict[str, int]:
    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute("BEGIN")
        ordinal = 0
        run_counts: dict[str, int] = {}

        def add_run(run_id: str, run_ord: int, status: str, user_msg_id: str, root_node: str, stamp: str):
            payload = {
                "id": run_id, "threadId": THREAD_ID, "ordinal": run_ord,
                "providerInstanceId": PROVIDER, "modelSelection": MODEL,
                "providerThreadId": None, "userMessageId": user_msg_id,
                "rootNodeId": root_node, "activeAttemptId": None, "status": status,
                "requestedAt": stamp, "startedAt": stamp,
                "completedAt": None if status == "running" else stamp,
                "checkpointId": None, "contextHandoffId": None,
            }
            conn.execute(
                "INSERT INTO orchestration_v2_projection_runs "
                "(run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,completed_at,payload_json,provider_instance_id) "
                "VALUES (?,?,?,?,NULL,?,?,?,?,?)",
                (run_id, THREAD_ID, run_ord, PROVIDER, status, stamp, payload["completedAt"], json.dumps(payload), PROVIDER),
            )

        def add_node(node_id: str, run_id: str, root_id: str, parent_id: str | None, kind: str, status: str, stamp: str):
            payload = {
                "id": node_id, "threadId": THREAD_ID, "runId": run_id, "parentNodeId": parent_id,
                "rootNodeId": root_id, "kind": kind, "status": status, "countsForRun": kind == "root_turn",
                "providerThreadId": None, "providerTurnId": None, "nativeItemRef": None,
                "runtimeRequestId": None, "checkpointScopeId": None,
                "startedAt": stamp, "completedAt": None if status == "running" else stamp,
            }
            conn.execute(
                "INSERT INTO orchestration_v2_projection_nodes "
                "(node_id,thread_id,run_id,parent_node_id,root_node_id,kind,status,started_at,completed_at,payload_json) "
                "VALUES (?,?,?,?,?,?,?,?,?,?)",
                (node_id, THREAD_ID, run_id, parent_id, root_id, kind, status, stamp, payload["completedAt"], json.dumps(payload)),
            )

        def add_item(item: dict):
            nonlocal ordinal
            ordinal += 1
            item["ordinal"] = ordinal
            run_key = item["runId"] or ""
            run_counts[run_key] = run_counts.get(run_key, 0) + 1
            conn.execute(
                "INSERT INTO orchestration_v2_projection_turn_items "
                "(turn_item_id,thread_id,run_id,node_id,ordinal,type,status,updated_at,payload_json) "
                "VALUES (?,?,?,?,?,?,?,?,?)",
                (item["id"], THREAD_ID, item["runId"], item["nodeId"], ordinal, item["type"], item["status"], item["updatedAt"], json.dumps(item)),
            )

        def add_message(msg_id: str, run_id: str, node_id: str, role: str, text: str, stamp: str):
            msg = {
                "id": msg_id, "threadId": THREAD_ID, "runId": run_id, "nodeId": node_id,
                "role": role, "text": text, "attachments": [], "streaming": False,
                "createdBy": "user" if role == "user" else "agent",
                "creationSource": "web" if role == "user" else "provider",
                "createdAt": stamp, "updatedAt": stamp,
            }
            conn.execute(
                "INSERT INTO orchestration_v2_projection_messages "
                "(message_id,thread_id,run_id,node_id,role,streaming,created_at,updated_at,payload_json,search_text) "
                "VALUES (?,?,?,?,?,0,?,?,?,?)",
                (msg_id, THREAD_ID, run_id, node_id, role, stamp, stamp, json.dumps(msg), text),
            )
            item = _base_item(f"ti_{msg_id}", run_id, node_id, 0, "completed", stamp,
                              "user_message" if role == "user" else "assistant_message")
            item.update({"messageId": msg_id, "text": text})
            if role == "user":
                item.update({"createdBy": "user", "creationSource": "web", "inputIntent": "turn_start", "attachments": []})
            else:
                item.update({"streaming": False})
            add_item(item)

        # Turns 1..11 exceed MAX_USER_TURNS_PER_PAGE (10) so Load earlier turns activates.
        for turn in range(1, 12):
            stamp = _ts(turn * 10)
            run_id, node_id = f"run_{turn:02d}", f"node_root_{turn:02d}"
            add_run(run_id, turn, "completed", f"msg_u_{turn:02d}", node_id, stamp)
            add_node(node_id, run_id, node_id, None, "root_turn", "completed", stamp)
            add_message(f"msg_u_{turn:02d}", run_id, node_id, "user", f"Early user prompt {turn:02d}", stamp)
            add_message(f"msg_a_{turn:02d}", run_id, node_id, "assistant", f"EARLY_TURN_{turn:02d}_MARKER verified.", stamp)

        # Turn 12: 210 completed tool calls (> 150 inline limit) trigger deferredWork folding.
        s12 = _ts(200)
        add_run("run_12", 12, "completed", "msg_u_12", "node_root_12", s12)
        add_node("node_root_12", "run_12", "node_root_12", None, "root_turn", "completed", s12)
        add_message("msg_u_12", "run_12", "node_root_12", "user", "Run bulk workspace tool sweep", s12)
        for idx in range(1, 211):
            t_item = _base_item(f"ti_bulk_{idx:03d}", "run_12", "node_root_12", 0, "completed", _ts(200 + idx), "command_execution")
            t_item.update({"input": f"echo completed-tool-{idx:03d}", "output": f"BULK_TOOL_OUT_{idx:03d}", "exitCode": 0})
            add_item(t_item)
        add_message("msg_a_12", "run_12", "node_root_12", "assistant", "Bulk 210-tool sweep completed (`BULK_SWEEP_DONE`).", _ts(420))

        # Turn 13: Failed + incomplete tool group (never folded into deferred completed work).
        s13 = _ts(450)
        add_run("run_13", 13, "failed", "msg_u_13", "node_root_13", s13)
        add_node("node_root_13", "run_13", "node_root_13", None, "root_turn", "failed", s13)
        add_message("msg_u_13", "run_13", "node_root_13", "user", "Run diagnostic failing check", s13)
        ok_cmd = _base_item("ti_failgrp_ok", "run_13", "node_root_13", 0, "completed", _ts(452), "command_execution")
        ok_cmd.update({"input": "echo diag-preflight-ok", "output": "PREFLIGHT_OK", "exitCode": 0})
        add_item(ok_cmd)
        bad_cmd = _base_item("ti_failgrp_err", "run_13", "node_root_13", 0, "failed", _ts(454), "command_execution")
        bad_cmd.update({"input": "verify-checksum --strict artifacts/release.bundle", "output": "FAILED_TOOL_OUTPUT_MARKER_E42", "exitCode": 1, "outputIndicatesFailure": True})
        add_item(bad_cmd)
        pending_cmd = _base_item("ti_failgrp_inc", "run_13", "node_root_13", 0, "pending", _ts(456), "command_execution")
        pending_cmd.update({"input": "verify-follow-up --unfinished", "output": "INCOMPLETE_TOOL_MARKER_PENDING", "completedAt": None})
        add_item(pending_cmd)
        add_message("msg_a_13", "run_13", "node_root_13", "assistant", "Diagnostic group reported failure (`FAILED_GROUP_SUMMARY`).", _ts(460))

        # Turn 14: Latest completed run with all preview links + active todo_list.
        s14 = _ts(500)
        add_run("run_14", 14, "completed", "msg_u_14", "node_root_14", s14)
        add_node("node_root_14", "run_14", "node_root_14", None, "root_turn", "completed", s14)
        add_node("node_todo_14", "run_14", "node_root_14", "node_root_14", "todo_list", "running", s14)
        add_message("msg_u_14", "run_14", "node_root_14", "user", "Show all preview fixtures and active checklist", s14)
        steps = [
            {"id": "step_1", "text": "Audit workspace fixtures", "status": "completed"},
            {"id": "step_2", "text": "Verify file previews and work groups", "status": "pending"},
            {"id": "step_3", "text": "Confirm disconnect recovery and stress loop", "status": "pending"},
        ]
        plan_payload = {
            "id": "plan_active_todo", "threadId": THREAD_ID, "runId": "run_14",
            "nodeId": "node_todo_14", "kind": "todo_list", "status": "active", "steps": steps,
        }
        conn.execute(
            "INSERT INTO orchestration_v2_projection_plans "
            "(plan_id,thread_id,run_id,node_id,kind,status,payload_json) VALUES (?,?,?,?,?,?,?)",
            ("plan_active_todo", THREAD_ID, "run_14", "node_todo_14", "todo_list", "active", json.dumps(plan_payload)),
        )
        todo_item = _base_item("ti_todo_14", "run_14", "node_todo_14", 0, "running", s14, "todo_list")
        todo_item.update({"planId": "plan_active_todo", "steps": steps})
        add_item(todo_item)
        add_message("msg_a_14", "run_14", "node_root_14", "assistant", _final_markdown(paths), _ts(510))

        for rk, cnt in run_counts.items():
            conn.execute(
                "INSERT OR REPLACE INTO orchestration_v2_projection_turn_item_counts (thread_id,run_key,item_count) VALUES (?,?,?)",
                (THREAD_ID, rk, cnt),
            )
        conn.execute(
            "INSERT OR REPLACE INTO orchestration_v2_projection_thread_item_counts (thread_id,item_count) VALUES (?,?)",
            (THREAD_ID, ordinal),
        )
        conn.execute(
            "UPDATE orchestration_v2_projection_threads SET updated_at=? WHERE thread_id=?",
            (_ts(520), THREAD_ID),
        )
        conn.execute(
            "UPDATE orchestration_v2_projection_metadata SET last_sequence = MAX(last_sequence, 500), updated_at=?",
            (_ts(520),),
        )
        conn.commit()
        conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        return {"totalTurnItems": ordinal, "completedTools": 210, "turns": 14}
    finally:
        conn.close()
