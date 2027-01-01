"""Exercise MCP provider discovery and both Antigravity negotiation styles via CLI peers.

python -B scripts/approval-journey/driver_delegation.py target/debug/coop-server.exe
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess

from websockets.sync.client import connect

from driver_matrix import completed, send
from driver_matrix_peers import build_peers
from run import HERE, ROOT, _write_node_wrapper, isolated_home, running_server, seed

SLUG = "gemini-4-neon"


def legacy_peer(home):
    binary = build_peers(home)
    descriptors = [
        dict(id="thought_level", type="select", options=[dict(id="low"), dict(id="high")]),
        dict(id="apiKey", type="select", options=[dict(id="SENSITIVE_FIXTURE")]),
    ]
    models = [dict(slug=SLUG, name="Gemini 4 Neon", isDefault=True, isCustom=False,
                   capabilities=dict(optionDescriptors=descriptors))]
    others = ["ag-xl", "AG_XL", "hidden-omitted", *[f"other-{i}" for i in range(10)]]
    models.extend(dict(slug=m, name=m, isCustom=False) for m in others)
    acp = dict(currentModelId="other-0", availableModels=[dict(modelId=m["slug"]) for m in models])
    modes = dict(availableModes=[dict(id="ask"), dict(id="plan")])
    env = dict(JOURNEY_DRIVER="antigravity", JOURNEY_MODELS=json.dumps(acp),
               JOURNEY_MODES=json.dumps(modes), JOURNEY_LOG=str(home / "acp.log"))
    return binary, models, env


def configure(home, scenario):
    node = shutil.which("node")
    if not node:
        raise RuntimeError("Node executable unavailable")
    if scenario == "ag-tiers":
        binary = _write_node_wrapper(home, "agy", HERE / "agy_tiered.mjs", node)
        advertised = json.loads((HERE / "agy-models.json").read_text("utf8"))
        assert len(advertised) == len({m["modelId"] for m in advertised}) == 23
        models = [dict(slug=m["modelId"], name=m["name"], isCustom=False) for m in advertised]
        env = {}
    else:
        binary, models, env = legacy_peer(home)
    codex = _write_node_wrapper(home, "codex", HERE / "driver_delegation.mjs", node)
    (home / "caches").mkdir()
    profile = home / "ag"
    profile.mkdir()
    # Discovery checks the instance profile independently of its cached catalog.
    # Keep the mock peer's inventory in its own home, with no credentials.
    catalog = profile / "catalog.json"
    catalog.write_text(json.dumps(dict(installed=True, models=models)), "utf8")
    shutil.copyfile(catalog, home / "caches/ag-work.json")
    instances = {
        "codex": dict(driver="codex", enabled=True,
                      config=dict(binaryPath=str(codex), setupMode="external")),
        "antigravity": dict(driver="antigravity", enabled=False),
        "ag-work": dict(driver="antigravity", enabled=True,
                        environment=[dict(name=k, value=v) for k, v in env.items()],
                        config=dict(binaryPath=str(binary), setupMode="external", homePath=str(profile))),
    }
    preset = dict(id="audit-1", name="Local Audit", readOnly=True,
                  modelSelection=dict(instanceId="ag-work", model=SLUG),
                  instructions="SENSITIVE_FIXTURE", skills=["quick-check"],
                  maxToolCalls=7, maxContextTokens=64000, maxTurnsFallback=8)
    return dict(providerInstances=instances, agentPresets=[preset],
                providerModelPreferences={"ag-work": dict(hiddenModels=["hidden-omitted"])})


def verify(home, db):
    rows = [json.loads(row[0]) for row in db.execute(
        "SELECT payload_json FROM orchestration_v2_projection_runs WHERE thread_id!='thr_journey'")]
    assert len(rows) == 5 and all(r["status"] == "completed" for r in rows), len(rows)
    ro, = [r for r in rows if r.get("presetReadOnly")]
    assert ro["presetId"] == "audit-1"
    assert ro["presetBudget"] == dict(maxToolCalls=7, maxContextTokens=64000, maxTurnsFallback=8)
    thread = json.loads(db.execute("SELECT payload_json FROM orchestration_v2_projection_threads "
                                   "WHERE thread_id=?", (ro["threadId"],)).fetchone()[0])
    assert thread["runtimeMode"] == "approval-required" and thread["interactionMode"] == "plan"
    assert thread["title"] == "AG_TASK_readonly"
    assert set(thread["tags"]) == {"coop:read-only", "coop:preset:audit-1"}

    raw = (home / "acp.log").read_text("utf8")
    calls = [json.loads(line[7:])["params"] for line in raw.splitlines() if line.startswith("config|")]
    assert [p["modelId"] for p in calls if "modelId" in p] == [SLUG] * 4, calls
    assert [p["value"] for p in calls if p.get("configId") == "thought_level"] == ["high"], calls
    assert [p["modeId"] for p in calls if "modeId" in p] == ["ask"] * 4 + ["plan"], calls
    assert raw.count("|turn|") == 5 and raw.count("Read-Only Sandbox Guard") == 1
    assert raw.count("SENSITIVE_FIXTURE") == 1 and raw.count("quick-check") == 1
    log = (home / "delegation.jsonl").read_text("utf8").splitlines()
    attempts = [json.loads(line) for line in log if '"tool":"delegate_task"' in line]
    assert [a["success"] for a in attempts] == [False] * 5 + [True] * 5
    with (home / "proof.jsonl").open("w", encoding="utf8") as stream:
        for row in rows:
            keys = ["status", "modelSelection", "presetReadOnly", "presetId", "presetBudget"]
            print(json.dumps({k: row.get(k) for k in keys}), file=stream)
    print("13 visible models, 5 rejected requests and 5 completed ACP children", flush=True)


def verify_tiers(home, db):
    # Each row states the independent expected base model, persisted level and exact ACP wire ID.
    expected = {
        "thought": (SLUG, "high", "gemini-4-neon-high"),
        "effort": (SLUG, "high", "gemini-4-neon-high"),
        "lower": ("gemini-4-carbon", "high", "gemini-4-carbon-high"),
        "current": (SLUG, None, "gemini-4-neon-medium"),
        "fallback": ("claude-opus-5-5", None, "claude-opus-5-5-high"),
        "suffix": (SLUG, "high", "gemini-4-neon-high"),
        "claude": ("claude-sonnet-5-5", "low", "claude-sonnet-5-5-low"),
        "exact": ("gemini-pro-orchestrator-neon", None, "gemini-pro-orchestrator-neon"),
    }
    rows = db.execute(
        "SELECT json_extract(t.payload_json,'$.title'), r.payload_json "
        "FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_threads t "
        "ON t.thread_id=r.thread_id WHERE r.thread_id!='thr_journey'").fetchall()
    assert sorted(title for title, _ in rows) == sorted("AG_TASK_" + key for key in expected), rows
    for title, payload in rows:
        slug, level, _ = expected[title.removeprefix("AG_TASK_")]
        run = json.loads(payload)
        assert run["status"] == "completed", title
        selection = run["modelSelection"]
        assert selection["instanceId"] == "ag-work" and selection["model"] == slug, selection
        options = [dict(id="thought_level", value=level)] if level else []
        assert selection.get("options", []) == options, (title, selection)

    sessions = {}
    for line in (home / "tiered.jsonl").read_text("utf8").splitlines():
        row = json.loads(line)
        sessions.setdefault(row.pop("sessionId"), []).append(row)
    assert sorted(calls[-1]["task"] for calls in sessions.values()) == sorted(expected), sessions
    for calls in sessions.values():
        task = calls[-1]["task"]
        wire = expected[task][2]
        current = "gemini-4-neon-medium"
        sequence = [dict(method="session/new", model=current)]
        if wire != current:
            sequence.append(dict(method="session/set_model", model=wire))
        sequence.extend([dict(method="session/set_mode", mode="ask"),
                         dict(method="session/prompt", model=wire, task=task)])
        assert calls == sequence, (task, calls)

    verify_inventory(home)
    print("23 ACP wire IDs, 8 catalog models, 8 completed children, no extra controls", flush=True)


def verify_inventory(home):
    normal = ["high", "low", "medium"]
    extended = normal + ["xhigh"]
    families = {SLUG: extended, "gemini-helium": extended, "gemini-4-hydrogen": extended,
                "gemini-4-carbon": normal, "claude-opus-5-5": normal, "claude-sonnet-5-5": normal,
                "gemini-pro-orchestrator": [], "gemini-pro-orchestrator-neon": []}
    logs = [json.loads(line) for line in (home / "delegation.jsonl").read_text("utf8").splitlines()]
    catalogs = [row["catalog"] for row in logs if "catalog" in row]
    assert len(catalogs) == 2, logs
    for catalog in catalogs:
        assert sorted(m["id"] for m in catalog) == sorted(families), catalog
        for model in catalog:
            levels = families[model["id"]]
            options = [(o["id"], sorted(o["values"])) for o in model.get("options", [])]
            assert options == ([("thought_level", levels)] if levels else []), model

    # A correct inventory can conceal a cache polluted with one slug per wire ID.
    cache, = (home / "acp-models").glob("*.json")
    _, entries = json.loads(cache.read_text("utf8"))
    observed = {row["slug"]: row["options"] for row in entries}
    assert len(observed) == len(entries) and observed.keys() <= families.keys(), entries
    current = {SLUG: "high", "gemini-4-carbon": "high",
               "claude-opus-5-5": "high", "claude-sonnet-5-5": "low"}
    for slug, tier in current.items():
        option, = observed[slug]
        assert option["id"] == "thought_level" and option["current"] == tier, (slug, option)
        assert sorted(option["choices"]) == families[slug], (slug, option)


def exercise(server, out_dir, scenario):
    with isolated_home(scenario, out_dir) as (home, project):
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith("GIT_")}
        env.update(HOME=str(home), USERPROFILE=str(home), GIT_CONFIG_NOSYSTEM="1",
                   GIT_CONFIG_GLOBAL=os.devnull)
        subprocess.run(["git", "init", "--quiet", "--template=", str(project)],
                       env=env, check=True, timeout=10)
        with running_server(server, ROOT / "apps/web/dist", scenario, home,
                            settings=configure(home, scenario)) as (addr, token, *_):
            url = f"ws://{addr}/ws?orchestrationProtocol=2"
            seed(url, token, project, scenario)
            with connect(url, proxy=None, additional_headers={"Authorization": f"Bearer {token}"}) as ws:
                send(ws, "thr_journey", "BEGIN_AG_DELEGATION")
                uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
                with closing(sqlite3.connect(uri, uri=True)) as db:
                    try:
                        completed(db, "thr_journey", "BEGIN_AG_DELEGATION")
                    except AssertionError as failure:
                        errors = db.execute(
                            "SELECT json_extract(payload_json,'$.failure.message') "
                            "FROM orchestration_v2_projection_turn_items "
                            "WHERE thread_id!='thr_journey' AND type='error'").fetchall()
                        if errors:
                            raise AssertionError((scenario, errors)) from failure
                        raise
                    if scenario == "ag-tiers":
                        verify_tiers(home, db)
                    else:
                        verify(home, db)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Driver verification requires Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--out-dir", type=Path, default=ROOT / ".tmp/matrix")
    args = parser.parse_args()
    for case in ("ag-mcp", "ag-tiers"):
        exercise(args.server.resolve(strict=True), args.out_dir, case)
