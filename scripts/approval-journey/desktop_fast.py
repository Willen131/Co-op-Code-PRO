"""Real Win32 warm launches or hidden-start activation on an isolated desktop.

python -B scripts/approval-journey/desktop_fast.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist --warm-launches 5 --require-fast
Use --heavy-mib 256 separately for a hidden slow launch and a timed --open.
No TCP debugger or input injection. The warm test deliberately ends only the
tracked desktop process between launches. A real PTY keeps its server occupied.
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import shutil
import tempfile
import time

import psutil

from desktop import HERE, ROOT, KERNEL, prepare
from desktop_stability import prepare_activation, disposable, document, elapsed
import desktop_win32 as win
from detached import answer_busy_quit, live, quit_tray, runtime, track, wait_until, webviews


# Runs after the shipped client has mounted and authenticated. The shell must
# survive each desktop crash, return new output and be closed by the last host.
KEEP_ALIVE = r"""
(async () => {
  const id = await window.desktopStabilityReady;
  const bridge = window.desktopBridge;
  const previous = (await bridge.getClientSettings()).desktopFast;
  const report = { id, generation: previous ? previous.generation + 1 : 0 };
  const terminal = { threadId:"warm-thread", terminalId:"term-1" };
  let socket;
  try {
    const [boot] = await bridge.readLocalEnvironmentBootstraps();
    const url = new URL("/ws", boot.wsBaseUrl);
    if (location.hostname !== "127.0.0.1" || boot.httpBaseUrl !== location.origin ||
        url.host !== location.host || url.protocol !== "ws:") throw Error("unexpected origin");
    const token = await bridge.getLocalEnvironmentBearerToken();
    const response = await fetch("/api/auth/websocket-ticket/rpc",
      {method:"POST", headers:{Authorization:"Bearer "+token}});
    if (!response.ok) throw Error("ticket unavailable");
    url.searchParams.set("wsTicket", (await response.json()).ticket);
    url.searchParams.set("orchestrationProtocol", "2");
    socket = new WebSocket(url);
    await new Promise((resolve,reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(Error("socket unavailable"));
    });
    function rpc(tag, payload, accept) {
      const id = crypto.randomUUID();
      const send = value => socket.send(JSON.stringify(value));
      return new Promise((resolve, reject) => {
        socket.onclose = () => reject(Error("closed during " + tag));
        socket.onmessage = ({data}) => {
          const item = JSON.parse(data);
          if (item.requestId !== id) return;
          if (item._tag === "Chunk") {
            send({_tag:"Ack",requestId:id});
            if (item.values.some(accept)) {
              send({_tag:"Interrupt",requestId:id,interruptors:[]});
              resolve();
            }
          } else if (item._tag === "Exit") {
            if (!accept && item.exit._tag === "Success") resolve(item.exit.value);
            else reject(Error("failed " + tag));
          }
        };
        send({_tag:"Request", id, tag, payload, headers:[]});
      });
    }
    if (!previous) {
      await rpc("projects.mutate", {type:"project.create", commandId:"warm-project",
        title:"Warm startup", projectId:"warm", workspaceRoot:WORKSPACE});
      await rpc("orchestration.dispatchCommand", {type:"thread.create", commandId:"warm-thread",
        threadId:terminal.threadId, projectId:"warm", title:"Keep server occupied",
        providerInstanceId:"codex", runtimeMode:"approval-required", interactionMode:"default",
        modelSelection:{instanceId:"codex",model:"gpt-6-astra"}});
      const shell = await rpc("terminal.open", {...terminal, cwd:WORKSPACE, shell:"cmd.exe"});
      if (!shell.pid || shell.status !== "running") throw Error("shell unavailable");
      report.shell = shell.pid;
    } else {
      report.shell = previous.shell;
    }
    const marker = "WARM_" + report.generation + "_";
    await rpc("terminal.write", {...terminal, expectedPid:report.shell, data:"echo "+marker+"%RANDOM%\r"});
    let text = "";
    await rpc("terminal.observe", terminal, event => {
      if (event.type === "snapshot") text = event.snapshot.history;
      if (event.type === "output") text += event.data;
      return new RegExp(marker+"[0-9]+").test(text);
    });
    if (report.generation === LAST_GENERATION) await rpc("terminal.close", terminal);
    report.echo = true;
  } catch (error) {
    report.error = String(error.message).slice(0, 100);
  } finally {
    socket?.close();
  }
  await bridge.setClientSettings({...await bridge.getClientSettings(),
    desktopStability:window.desktopStabilityReport, desktopFast:report});
})();
"""


def terminal(home, info, doc, index):
    def current():
        assert KERNEL.WaitForSingleObject(info.process, 0) == 258
        try:
            data = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            return None
        result = data.get("settings", data).get("desktopFast")
        if not result or result["id"] != doc["documentId"]:
            return None
        assert result.get("echo") and result["generation"] == index, result
        return result["shell"]

    return wait_until("interactive PTY reply", current, 30)


def activate(scene, name, job, fixture, primary, pump, row):
    home = fixture[0]
    target = home / "project"
    with (home / "activation.json").open("w+b") as output:
        started = time.perf_counter()
        with win.suspended(name, job, fixture, "--open", str(target), output=output) as child:
            resumed = time.perf_counter()
            win.resume(child)
            while "activationVisibleMs" not in row or "secondaryExitMs" not in row:
                pump()
                if "activationVisibleMs" not in row:
                    windows = win.windows(scene, primary)
                    if windows.get(win.SPLASH, (None, False))[1]:
                        row["activationVisibleMs"] = elapsed(started)
                        row["activationFromResumeMs"] = elapsed(resumed)
                if "secondaryExitMs" not in row and KERNEL.WaitForSingleObject(child.process, 0) == 0:
                    row["secondaryExitMs"] = elapsed(started)
                    win.clean_exit(child, 0)
                if elapsed(started) > 5000:
                    raise TimeoutError("secondary process exit or visible startup splash")
                time.sleep(0.001)
        output.seek(0)
        reply = row["activation"] = json.load(output)
        assert reply["pid"] == primary.pid and reply["status"] == "starting", reply
    return target


def classify(row):
    shown = [event for event in row["events"] if event["visible"]]
    main = next(event for event in shown if event["window"] == win.MAIN)
    row["mainEventMs"] = main["ms"]
    row["splashEventsMs"] = [e["ms"] for e in shown if e["window"] == win.SPLASH]
    if "activationVisibleMs" in row:
        assert row["splashEventsMs"] and row["splashEventsMs"][0] <= main["ms"]
        assert row["activationVisibleMs"] < 100 and row["secondaryExitMs"] < 100, row
    elif row["mainVisibleMs"] < 300:
        # Reject an unclassified SHOW that may have been destroyed before delivery.
        assert not row["splashEventsMs"] and not any(e["window"] == "unknown" for e in shown), row
        row["fastNoFlash"] = True
    else:
        row["fastNoFlash"] = None


def observe(scene, name, job, fixture, info, row, started, heavy):
    events = row["events"] = []
    target = None
    with win.visibility(info, events) as pump:
        row["resumedMs"] = elapsed(started)
        while True:
            pump()
            windows = win.windows(scene, info)
            for kind, key in ((win.TRAY, "trayCreatedMs"), (win.SPLASH, "splashCreatedMs"),
                              (win.MAIN, "mainCreatedMs")):
                if kind in windows and key not in row:
                    row[key] = elapsed(started)
                    counts = win.counters(info.process)
                    row.setdefault("desktopResources", {})[key] = {
                        "readBytes": counts["readBytes"],
                        "cpuMs": (counts["kernel100ns"] + counts["user100ns"]) / 10_000,
                    }
            if windows.get(win.MAIN, (None, False))[1]:
                row["mainVisibleMs"] = elapsed(started)
                assert not windows.get(win.SPLASH, (None, False))[1]
                break
            if heavy and not target and win.SPLASH in windows:
                assert not windows[win.SPLASH][1] and not any(e["visible"] for e in events)
                target = activate(scene, name, job, fixture, info, pump, row)
            if elapsed(started) > 90_000:
                raise TimeoutError("desktop main HWND")
            time.sleep(0.001)

        def main_event():
            pump()
            return any(e["window"] == win.MAIN and e["visible"] for e in events)

        wait_until("main window SHOW", main_event, 3)
    assert not heavy or target
    return target


def end_tracked_host(info):
    win.checked(KERNEL.TerminateProcess(info.process, 99))
    assert KERNEL.WaitForSingleObject(info.process, 5000) == 0
    code = w.DWORD()
    win.checked(KERNEL.GetExitCodeProcess(info.process, c.byref(code)))
    assert code.value == 99


def exercise(fixture, args, evidence):
    home = fixture[0]
    heavy = bool(args.heavy_mib)
    last = 0 if heavy else args.warm_launches
    documents, tracked = [], set()
    evidence["shellDesktop"] = args.shell_desktop
    with win.isolated(args.shell_desktop) as (scene, name, job):
        for index in range(last + 1):
            row = dict(launch=index)
            evidence["launches"].append(row)
            wall = time.time()
            started = time.perf_counter()
            with win.suspended(name, job, fixture, *(["--tray-start"] if heavy else [])) as info:
                row["createdSuspendedMs"] = elapsed(started)
                row["desktopPid"] = info.pid
                target = observe(scene, name, job, fixture, info, row, started, heavy)
                doc = document(home, info, documents, target)
                row.update(documentId=doc["documentId"], documentMs=elapsed(started))
                if target:
                    row["workspaceDelivered"] = True
                parent = psutil.Process(info.pid)
                tracked.add(parent)
                track(parent, tracked)
                current = set(parent.children(recursive=True))
                candidates = set(current)
                if args.immediate_restart and index:
                    # A surviving WebView2 broker remains in our original Job. Count
                    # it only while it still owns the isolated profile.
                    for prior in previous_views:
                        if live(prior) and win.isolated_profile(prior.cmdline(), home / "EBWebView"):
                            candidates.add(prior)
                            candidates.update(prior.children(recursive=True))
                views = webviews(candidates, home)
                previous_views = views
                tracked.update(views)
                # Retrospective creation times avoid opening child processes in the timed path.
                row["browserStartMs"] = min(round((p.create_time() - wall) * 1000, 3)
                                            for p in views if live(p) and not any(
                                                a.startswith("--type=") for a in p.cmdline()))
                row["rendererStartMs"] = min(round((p.create_time() - wall) * 1000, 3)
                                             for p in views if live(p) and "--type=renderer" in p.cmdline())
                record = runtime(home, doc)
                row["serverPid"] = record["pid"]
                if not index:
                    daemon = psutil.Process(record["pid"])
                    assert daemon in current and daemon.parent() == parent
                    argv = daemon.cmdline()
                    assert Path(argv[argv.index("--home-dir") + 1]).samefile(home)
                    assert Path(daemon.exe()).resolve().is_relative_to((home.parent / "cache").resolve())
                    created = record["processCreationTime"]
                assert live(daemon) and daemon.pid == record["pid"] and created == record["processCreationTime"]
                if not heavy:
                    row["shellPid"] = terminal(home, info, doc, index)
                    if not index:
                        shell = psutil.Process(row["shellPid"])
                        assert daemon in shell.parents() and shell.name().lower() == "cmd.exe"
                        tracked.add(shell)
                    assert shell.pid == row["shellPid"]
                    if index == last:
                        wait_until("terminal closed", lambda: not live(shell), 10)
                    else:
                        assert live(shell)
                if index < last:
                    end_tracked_host(info)
                    row["intentionalHostExit"] = 99
                    if not args.immediate_restart:
                        _, remaining = psutil.wait_procs(views, timeout=15)
                        assert not remaining
                    assert live(daemon) and live(shell)
                else:
                    quit_tray(scene, parent)
                    if heavy:
                        evidence["quitConfirmation"] = answer_busy_quit(
                            scene, parent, confirm=True, permit_idle_exit=True)
                    win.clean_exit(info, 60000)
                    row["exitCode"] = 0
            print(json.dumps(row), flush=True)
        try:
            wait_until("job drained", lambda: win.accounting(job)["active"] == 0, 15)
        except TimeoutError:
            evidence["job"] = win.accounting(job)
            evidence["survivors"] = [(p.pid, p.name()) for p in tracked if live(p)]
            raise
        evidence["job"] = win.accounting(job)
        assert not [p.pid for p in tracked if live(p)]
    assert not (home / "logs/crash-last.txt").exists()
    log = (home / "logs/desktop.log").read_text("utf8", errors="replace")
    assert "panicked at" not in log
    if heavy:
        assert any("server startup phase" in line and "heavy=true" in line for line in log.splitlines())
    for row in evidence["launches"]:
        classify(row)
    evidence["warmFastSamples"] = sum(row.get("fastNoFlash") is True for row in evidence["launches"][1:])
    if args.require_fast and not evidence["warmFastSamples"]:
        raise AssertionError("no warm main window was observed within 300 ms")


def run(args):
    scratch = ROOT / ".tmp/fast"
    assert scratch.resolve().is_relative_to(ROOT)
    scratch.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(prefix="startup-", dir=scratch))
    print("Evidence", out, flush=True)
    evidence = dict(heavyMiB=args.heavy_mib, immediateRestart=args.immediate_restart, launches=[])
    with disposable(scratch) as tmp:
        fixture = prepare(tmp, args)
        home, _, _, dist = fixture
        driver = HERE / "desktop_stability.mjs"
        shutil.copyfile(driver, dist / "journey.js")
        if args.heavy_mib:
            prepare_activation(home, dist, args.heavy_mib)
        else:
            with (dist / "journey.js").open("a", encoding="utf8") as file:
                file.write("\n;" + KEEP_ALIVE.replace("WORKSPACE", json.dumps(str(home / "project")))
                           .replace("LAST_GENERATION", str(args.warm_launches)))
        try:
            exercise(fixture, args, evidence)
            evidence["passed"] = True
        finally:
            log = home / "logs/desktop.log"
            if log.exists():
                # Limit persisted traces to phase labels and wall-clock stamps.
                markers = ("resolved initial desktop window bounds", "Windows notifications unavailable",
                           "Shell_NotifyIconW registration failed", "authorization exchange")
                phases = [dict(at=line.split()[0], phase=marker)
                          for line in log.read_text("utf8", errors="replace").splitlines()
                          for marker in markers if marker in line]
                evidence["phases"] = phases
            (out / "result.json").write_text(json.dumps(evidence, indent=2), "utf8")
            print(json.dumps(evidence), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("desktop", "server", "dist"):
        parser.add_argument(key, type=Path)
    parser.add_argument("--warm-launches", type=int, default=5)
    parser.add_argument("--require-fast", action="store_true")
    parser.add_argument("--immediate-restart", action="store_true",
                        help="restart once the GUI process exits without waiting for its WebView2 children")
    parser.add_argument("--heavy-mib", type=int, default=0)
    parser.add_argument("--shell-desktop", action="store_true", help="Use the real Explorer tray and desktop")
    args = parser.parse_args()
    if os.name != "nt" or not __debug__ or args.warm_launches < 1 or args.heavy_mib < 0:
        parser.error("Windows, enabled assertions, positive launch count and nonnegative MiB required")
    if args.heavy_mib and args.require_fast:
        parser.error("--require-fast applies only to warm launches")
    for path in (args.desktop, args.server, args.dist):
        if not path.resolve(strict=True).is_relative_to(ROOT):
            parser.error("inputs must be inside this checkout")
    run(args)
