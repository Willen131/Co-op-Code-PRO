"""Verify Cursor, Pi and Muse question replies via the loopback gateway and CLI peers.

python -B scripts/approval-journey/qa_native.py target/debug/coop-server.exe
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import shutil
import sqlite3

from queue_resume import Gateway
from run import HERE, ROOT, _write_node_wrapper, isolated_home, request, running_server

MODELS = {"cursor": "sonnet-4.5", "pi": "claude-sonnet-4", "muse": "muse-1"}


def configure(home):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node executable not found")
    (home / "caches").mkdir()
    instances = {}
    for driver, model in MODELS.items():
        exe = _write_node_wrapper(home, driver, HERE / "qa_native.mjs", node)
        profile = home / "profiles" / driver
        profile.mkdir(parents=True)
        instances[driver] = dict(
            driver=driver, enabled=True,
            config=dict(setupMode="external", homePath=str(profile), binaryPath=str(exe)),
            environment=[dict(name="JOURNEY_DRIVER", value=driver)])
        cache = dict(installed=True, auth=dict(status="authenticated"),
                     models=[dict(slug=model, name=model, isCustom=False)])
        (home / "caches" / f"{driver}.json").write_text(json.dumps(cache), "utf8")
    return dict(providerInstances=instances)


class Journey:
    def __init__(self, driver, db, commands, events):
        self.driver, self.db = driver, db
        self.commands, self.events = commands, events

    def command(self, kind, suffix, **fields):
        return request(self.commands, "orchestration.dispatchCommand", type=kind,
                       threadId=self.driver, commandId=f"{self.driver}-{suffix}", **fields)

    def receive(self):
        frame = json.loads(self.events.recv(timeout=15))
        assert frame["_tag"] == "Chunk" and frame["requestId"] == "probe", frame
        self.events.send(json.dumps(dict(_tag="Ack", requestId="probe")))
        return frame["values"]

    def start(self):
        self.command("thread.create", "create", projectId="qa", title=self.driver,
                     providerInstanceId=self.driver, runtimeMode="approval-required",
                     interactionMode="default", modelSelection=dict(
                         instanceId=self.driver, model=MODELS[self.driver]))
        self.events.send(json.dumps(dict(
            _tag="Request", id="probe", tag="orchestration.subscribeThread", headers=[],
            payload=dict(threadId=self.driver, acceptBoundedSnapshot=True))))
        assert self.receive()[0]["kind"] == "snapshot"
        self.command("message.dispatch", "ask", messageId=f"{self.driver}-msg", text="qa ask",
                     attachments=[], createdBy="user", creationSource="web",
                     dispatchMode=dict(type="start_immediately"))

    def wait_for(self, ready):
        # Wake on committed thread changes. The database is a read-only observer.
        for _ in range(128):
            if ready():
                return
            self.receive()
        raise AssertionError(f"{self.driver}: expected transition did not occur")

    def pending(self):
        return self.db.execute(
            "SELECT payload_json FROM orchestration_v2_projection_turn_items "
            "WHERE thread_id=? AND type='user_input_request' AND status='waiting'",
            [self.driver]).fetchall()

    def question(self):
        self.wait_for(self.pending)
        (payload,), = self.pending()
        item = json.loads(payload)
        return item["requestId"], item["questions"]

    def completed(self, turns):
        self.wait_for(lambda: self.db.execute(
            "SELECT count(*) FROM orchestration_v2_projection_runs "
            "WHERE thread_id=? AND status='completed'", [self.driver]).fetchone() == (turns,))

    def respond(self, request_id, suffix, **answers):
        self.command("runtime-request.respond", suffix, requestId=request_id, answers=answers)

    def reject(self, request_id, suffix, reason, **answers):
        try:
            self.respond(request_id, suffix, **answers)
        except RuntimeError as error:
            defect = error.args[0]["exit"]["cause"][0]["defect"]
            assert defect["status"] == 400 and reason in defect["message"], defect
            (pending,), = self.pending()
            assert json.loads(pending)["requestId"] == request_id
            return
        raise AssertionError("Accepted invalid answer " + suffix)


def cursor(journey):
    request_id, (question,) = journey.question()
    assert question["multiSelect"]
    assert [o["value"] for o in question["options"]] == ["x", "y", "z"]
    # Cursor's --print process exits before the answer starts the next turn.
    journey.completed(1)
    journey.respond(request_id, "answer", q=["y", "x", "custom"])
    journey.completed(2)
    assert journey.db.execute(
        "SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE "
        "thread_id='cursor' AND type='user_input_request' AND status='completed'"
    ).fetchone() == (1,)
    return [dict(resume=False, answer=False), dict(resume=True, answer=True)]


def pi(journey):
    request_id, (question,) = journey.question()
    assert question["allowCustomAnswer"] is False
    journey.reject(request_id, "foreign", "invalid choice", value="custom")
    journey.respond(request_id, "select", value="y")
    for action in ["input", "editor", "cancel"]:
        request_id, (question,) = journey.question()
        assert question["allowCustomAnswer"] and question["options"] == []
        if action == "input":
            journey.respond(request_id, action, value="answer one")
        elif action == "editor":
            assert question["initialAnswer"] == "Draft"
            journey.respond(request_id, action, value="updated\nnext")
        else:
            journey.command("thread.user-input.dismiss", action, requestId=request_id)
    journey.completed(1)
    return [
        dict(type="extension_ui_response", id="ext-0", value="y"),
        dict(type="extension_ui_response", id="ext-1", value="answer one"),
        dict(type="extension_ui_response", id="ext-2", value="updated\nnext"),
        dict(type="extension_ui_response", id="ext-3", cancelled=True),
    ]


def muse(journey):
    request_id, questions = journey.question()
    assert len(questions) == 2
    for question in questions:
        assert question["allowCustomAnswerWithOptions"] is False
        assert question["maxCustomLength"] == 500
        assert question["minSelections"] == question["maxSelections"] == 2
    journey.reject(request_id, "mixed", "either", many=["x", "custom"], free=["text"])
    journey.reject(request_id, "min", "at least", many=["x"], free=["text"])
    journey.reject(request_id, "max", "at most", many=["x", "y", "z"], free=["text"])
    journey.reject(request_id, "long", "500", many=["x", "y"], free=["填" * 501])
    journey.respond(request_id, "answer", many=["y", "x"], free=["填" * 500])
    journey.completed(1)
    return [dict(method="userInput/answer", answers=[
        dict(questionId="many", selectedLabels=["Second", "First"]),
        dict(questionId="free", freeText="填" * 500)])]


def main(server):
    with isolated_home("questions", ROOT / ".tmp/qa-native") as (home, project):
        with running_server(server, ROOT / "apps/web/dist", "questions", home,
                            settings=configure(home)) as (addr, token, *_):
            gateway = Gateway(addr, token)
            uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
            with gateway.socket() as ws, closing(sqlite3.connect(uri, uri=True)) as db:
                request(ws, "projects.mutate", type="project.create", commandId="create-project",
                        projectId="qa", title="Questions", workspaceRoot=str(project))
                request(ws, "server.refreshProviders")
                for driver, verify in [("cursor", cursor), ("pi", pi), ("muse", muse)]:
                    with gateway.socket() as events:
                        journey = Journey(driver, db, ws, events)
                        journey.start()
                        expected = verify(journey)
                    wire = (home / f"{driver}.jsonl").read_text("utf8").splitlines()
                    assert [json.loads(line) for line in wire] == expected, driver
                    print(f"{driver} passed, {len(wire)} peer frames", flush=True)
                assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Question verification requires assertions enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    main(parser.parse_args().server.resolve(strict=True))
