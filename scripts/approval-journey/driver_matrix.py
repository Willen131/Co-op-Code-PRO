"""python -B scripts/approval-journey/driver_matrix.py target/debug/coop-server.exe

Use a loopback gateway, isolated settings, real provider subprocesses speaking
fixture protocols and a read-only observer of durable state. Requires rustc.
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import time

from websockets.sync.client import connect

from driver_matrix_peers import build_peers
from run import ROOT, isolated_home, request, running_server

# Instance, native model, native option. The two OpenCode profiles intentionally
# share the same model name and advertise different context limits.
CASES = [
    ("codex", "gpt-5.4", "reasoningEffort"),
    ("claudeAgent", "claude-sonnet-4-6", "effort"),
    ("opencode", "openai/gpt-5.4", "variant"),
    ("opencode-v1", "openai/gpt-5.4", "variant"),
    ("cursor", "sonnet-4.5", "reasoning"),
    ("pi", "claude-sonnet-4", "thinking"),
    ("muse", "muse-1", "reasoningEffort"),
    ("antigravity", "gemini-2.5-pro", "effort"),
    ("kiro", "claude-sonnet-4", "effort"),
    ("grok", "grok-3", "reasoningEffort"),
    ("fx", "fx-1", "effort"),
    ("acpRegistry", "gemini-2.5-pro", "thought_level"),
]
DISPATCH = "orchestration.dispatchCommand"


def peer(instance):
    return {"opencode": "opencode_v2", "opencode-v1": "opencode_v1"}.get(instance, instance)


def configure(home):
    binary = build_peers(home)
    (home / "caches").mkdir()
    instances = {}
    for index, (instance, model, key) in enumerate(CASES):
        driver = instance.split("-")[0]
        profile = home / "profiles" / instance
        profile.mkdir(parents=True)
        next_model = model + "-next"
        config = dict(setupMode="external", homePath=str(profile),
                      customModels=[dict(slug=next_model, name=next_model,
                                         maxContextTokens=200000 + index)])
        if driver == "acpRegistry":
            config.update(commandPath=str(binary), commandArgs=["--acp"])
        else:
            name = {"codex": "codex", "claudeAgent": "claude"}.get(driver, "peer")
            config.update(binaryPath=str(binary.with_name(name + binary.suffix)))
        environment = dict(JOURNEY_LOG=str(home / f"{instance}.log"),
                           JOURNEY_DRIVER=peer(instance), JOURNEY_SANDBOX_DIR=str(profile))
        instances[instance] = dict(driver=driver, enabled=True, config=config,
                                   environment=[dict(name=k, value=v) for k, v in environment.items()])
        choices = [dict(id=value) for value in ("high", "xhigh", "ultrathink")]
        descriptors = [dict(id=key, type="select", options=choices, promptInjectedValues=["ultrathink"])]
        if driver == "claudeAgent":
            descriptors.append(dict(id="ultracode", type="boolean"))
        cache = dict(installed=True, auth=dict(status="authenticated"), models=[
            dict(slug=model, name=model, isCustom=False, contextWindow=100000 + index,
                 capabilities=dict(optionDescriptors=descriptors))])
        (home / "caches" / f"{instance}.json").write_text(json.dumps(cache), encoding="utf8")
    return dict(providerInstances=instances)


def check_catalog(ws):
    windows = {}
    response = request(ws, "server.refreshProviders")
    providers = {entry["instanceId"]: entry for entry in response["providers"]}
    for index, (instance, model, _) in enumerate(CASES):
        provider = providers[instance]
        assert provider["driver"] == instance.split("-")[0], instance
        limits = {m["slug"]: m.get("maxContextTokens") for m in provider["models"]}
        assert limits.get(model) == 100000 + index, (instance, limits)
        assert limits.get(model + "-next") == 200000 + index, (instance, limits)
        windows[instance] = {name: limits[name] for name in (model, model + "-next")}
    return windows


def send(ws, instance, command, **fields):
    return request(ws, DISPATCH, type="message.dispatch", commandId=command, threadId=instance,
                   messageId=command, text=command, attachments=[], createdBy="user",
                   creationSource="web", dispatchMode=dict(type="start_immediately"), **fields)


def reject(ws, db, instance, model, key):
    valid = dict(id=key, value="high")
    tests = dict(unknown=[dict(id="unsupported", value=True)], duplicate=[valid, valid],
                 invalid=[dict(id=key, value="--invalid")],
                 prompt=[dict(id=key, value="ultrathink")])
    rejected = {}
    # Include a sibling OpenCode instance with the identical driver and slug.
    target = {"codex": "claudeAgent", "opencode": "opencode-v1",
              "opencode-v1": "opencode"}.get(instance, "codex")
    target_model, = (slug for name, slug, _ in CASES if name == target)
    command = f"reject-{instance}-foreign"
    try:
        send(ws, instance, command, context=dict(version=1, records=[], oneOffModelSelection=dict(
            instanceId=target, model=target_model)))
    except RuntimeError as failure:
        frame, = failure.args
        assert frame["requestId"] == command and frame["exit"]["_tag"] == "Failure", frame
        reason, = frame["exit"]["cause"]
        defect = reason["defect"]
        assert defect["status"] == 400 and "oneOffModelSelection" in defect["message"], frame
        rejected["crossInstance"] = defect["status"]
    else:
        raise AssertionError(f"gateway accepted {command}")
    for kind, options in tests.items():
        command = f"reject-{instance}-{kind}"
        selection = dict(instanceId=instance, model=model, options=options)
        fields = (dict(context=dict(oneOffModelSelection=selection)) if kind == "unknown"
                  else dict(modelSelection=selection))
        try:
            send(ws, instance, command, **fields)
        except RuntimeError as failure:
            frame, = failure.args
            assert frame["requestId"] == command and frame["exit"]["_tag"] == "Failure", frame
            reason, = frame["exit"]["cause"]
            defect = reason["defect"]
            assert defect["status"] == 400 and defect["code"] == "RpcError", frame
            rejected[kind] = defect["status"]
            message = defect["message"].lower()
            assert "option" in message and message.startswith("bad request:"), frame
        else:
            raise AssertionError(f"gateway accepted {command}")
    for table in ("projection_messages", "projection_runs", "projection_provider_turns",
                  "projection_context_handoffs", "effect_outbox"):
        rows = db.execute(f"SELECT count(*) FROM orchestration_v2_{table} WHERE thread_id=?",
                          (instance,)).fetchone()
        assert rows == (0,), (instance, table, rows)
    return rejected


def completed(db, instance, command):
    deadline = time.monotonic() + 25
    while True:
        row = db.execute("SELECT status, payload_json FROM orchestration_v2_projection_runs "
                         "WHERE thread_id=? AND run_id=?", (instance, "run:" + command)).fetchone()
        if row and row[0] == "completed":
            return json.loads(row[1])
        if (row and row[0] in ("failed", "cancelled", "interrupted")) or time.monotonic() > deadline:
            errors = db.execute("SELECT payload_json FROM orchestration_v2_projection_turn_items "
                                "WHERE thread_id=? AND type='error'", (instance,)).fetchall()
            raise AssertionError((command, row[0] if row else None, errors))
        time.sleep(0.05)


def check_wire(instance, model, delta, first):
    lines = delta.splitlines()
    turn, = (line.split("|raw=", 1)[1] for line in lines if "|turn|" in line)
    expected = "high" if first else None
    if instance == "codex":
        params = json.loads(turn)["params"]["collaborationMode"]["settings"]
        assert params["model"] == model and params.get("reasoning_effort") == expected, params
    elif instance in ("claudeAgent", "cursor", "pi"):
        assert f"arg|--model|{model}" in lines, instance
        if instance == "claudeAgent":
            assert ("arg|--effort|xhigh" in lines) == first, instance
            assert ("arg|ultracode|true" in lines) == first, instance
        if instance == "pi":
            assert ("arg|--thinking|high" in lines) == first, instance
    elif instance == "muse":
        assert json.loads(turn)["params"].get("reasoningEffort") == expected, instance
    elif instance.startswith("opencode"):
        assert peer(instance) + "|turn|" in delta, instance
        if instance == "opencode":
            row, = (json.loads(line[6:]) for line in lines if line.startswith("model|"))
            cfg = row["model"]
            assert cfg["id"] == model.split("/")[1] and cfg.get("variant") == expected, cfg
        else:
            row = json.loads(turn)
            assert row["model"]["modelID"] == model.split("/")[1], instance
            assert row.get("variant") == expected, instance
    else:
        configs = [json.loads(line[7:])["params"] for line in lines if line.startswith("config|")]
        assert any(c.get("modelId") == model or
                   (c.get("configId") == "model" and c["value"] == model) for c in configs), configs
        levels = [c["value"] for c in configs if c.get("configId") in
                  ("thought_level", "effortLevel", "effort", "reasoningEffort")]
        assert levels == ([expected] if first else []), configs


def measure(db, instance, model, original_model):
    turn, context = db.execute(
        "SELECT t.payload_json, p.payload_json FROM orchestration_v2_projection_provider_turns t "
        "JOIN orchestration_v2_projection_provider_threads p ON p.provider_thread_id=t.provider_thread_id "
        "WHERE t.thread_id=? ORDER BY t.ordinal DESC LIMIT 1", (instance,)).fetchone()
    usage = json.loads(turn)["turnTokenUsage"]
    reading = json.loads(context)["contextUsage"]
    assert reading["usedTokens"] == 512 and reading["model"] == model, reading
    assert reading.get("maxTokens") == (65536 if original_model else None), reading
    assert usage["outputTokens"] == 100 and 380 <= usage["outputDurationMs"] < 1100, usage
    return dict(usage=usage, context=reading, tokensPerSecond=100000 / usage["outputDurationMs"])


def exercise(ws, db, home, windows, instance, model, key):
    legacy = instance == "claudeAgent"
    initial = [dict(id=key, value="ultracode" if legacy else "high")]
    expected = [dict(id="effort", value="xhigh"), dict(id="ultracode", value=True)] if legacy else initial
    request(ws, DISPATCH, type="thread.create", commandId="create-" + instance,
            threadId=instance, projectId="matrix", title=instance, providerInstanceId=instance,
            runtimeMode="approval-required", interactionMode="default",
            modelSelection=dict(instanceId=instance, model=model, options=initial))
    log = home / f"{instance}.log"
    rejected = reject(ws, db, instance, model, key)
    assert not log.exists() or "|turn|" not in log.read_text("utf8"), instance
    evidence = dict(instance=instance, rejected=rejected, windows=windows[instance], turns=[])
    offset = 0
    for phase in ("initial", "stale", "switched"):
        first = phase == "initial"
        if phase == "stale":
            # Simulate a provider withdrawing a capability after the user saved it.
            cache_path = home / "caches" / f"{instance}.json"
            cache = json.loads(cache_path.read_text("utf8"))
            cache["models"][0]["capabilities"]["optionDescriptors"] = [
                dict(id=key, type="select", options=[dict(id="low")])]
            cache_path.write_text(json.dumps(cache), encoding="utf8")
        if phase == "switched":
            model += "-next"
            request(ws, DISPATCH, type="thread.model-selection.set", commandId="switch-" + instance,
                    threadId=instance, modelSelection=dict(instanceId=instance, model=model))
        command = f"{phase}-{instance}"
        send(ws, instance, command)
        run = completed(db, instance, command)
        selected = run["modelSelection"]
        assert selected["instanceId"] == instance and selected["model"] == model, selected
        assert selected.get("options", []) == (expected if first else []), selected
        wire = log.read_text("utf8")
        delta, offset = wire[offset:], len(wire)
        assert delta.count("|turn|") == 1 and command in delta, command
        assert "ultrathink" not in delta and "reject-" not in delta, instance
        check_wire(instance, model, delta, first)
        capture = dict(phase=phase, selection=selected, status=run["status"])
        if instance in ("antigravity", "kiro", "grok", "fx", "acpRegistry"):
            capture["telemetry"] = measure(db, instance, model, phase != "switched")
        evidence["turns"].append(capture)
    if instance == "codex":
        temporary = model.removesuffix("-next")
        for phase, executed in (("same-instance", temporary), ("restored", model)):
            context = dict(version=1, records=[])
            if phase == "same-instance":
                context["oneOffModelSelection"] = dict(instanceId=instance, model=temporary)
            command = f"{phase}-{instance}"
            send(ws, instance, command, context=context)
            run = completed(db, instance, command)
            wire = log.read_text("utf8")
            delta, offset = wire[offset:], len(wire)
            assert command in delta and run["providerInstanceId"] == instance, run
            check_wire(instance, executed, delta, False)
            row, = db.execute(
                "SELECT json_extract(payload_json,'$.modelSelection.model') "
                "FROM orchestration_v2_projection_threads WHERE thread_id=?", (instance,)).fetchone()
            assert row == model, (phase, row)
            evidence["turns"].append(dict(phase=phase, executed=executed, status=run["status"]))
    with (home / "matrix.jsonl").open("a", encoding="utf8") as stream:
        print(json.dumps(evidence), file=stream)
    print(instance, "passed", flush=True)


def main(server):
    with isolated_home("drivers", ROOT / ".tmp/matrix") as (home, project):
        settings = configure(home)
        with running_server(server, ROOT / "apps/web/dist", "drivers", home,
                            settings=settings) as (addr, token, *_):
            uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
            with connect(f"ws://{addr}/ws?orchestrationProtocol=2", proxy=None,
                         additional_headers={"Authorization": f"Bearer {token}"}) as ws, \
                    closing(sqlite3.connect(uri, uri=True)) as db:
                request(ws, "projects.mutate", type="project.create", commandId="create-project",
                        projectId="matrix", title="Matrix", workspaceRoot=str(project))
                windows = check_catalog(ws)
                for case in CASES:
                    exercise(ws, db, home, windows, *case)
                assert check_catalog(ws) == windows
                assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Driver verification requires Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    main(parser.parse_args().server.resolve(strict=True))
