"""Exercise interactive Windows startup, close-to-tray, wake and WebView2 crash recovery.

python -B scripts/approval-journey/desktop_stability.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist --shell-desktop --rounds 20 --idle
Use --heavy-mib 128 in a separate run to verify startup forwarding during SQLite backup.
An optional --extension Python file can implement setup(home, dist), before_tray(home),
after_rebuild(home), verify(home). Append document scripts to dist/journey.js in setup.
Each hook must bound its own waits and may return a JSON-serializable summary.
"""
import argparse
from contextlib import closing, contextmanager
import json
import os
from pathlib import Path
import runpy
import shutil
import sqlite3
from statistics import median
import tempfile
import time

import psutil

from desktop import HERE, KERNEL, ROOT, prepare
import desktop_thread_idle as idle_threads
import desktop_win32 as win
from desktop_win32 import MAIN, SPLASH, TRAY
from detached import answer_busy_quit, live, quit_tray, runtime, track, wait_until


def elapsed(start):
    return round((time.perf_counter() - start) * 1000, 3)


def database(home, mib):
    with closing(sqlite3.connect(home / "userdata/statev2.sqlite")) as db:
        db.execute("CREATE TABLE startup_fixture(payload BLOB)")
        db.executemany("INSERT INTO startup_fixture VALUES (zeroblob(1048576))", [()] * mib)
        db.commit()


def prepare_activation(home, dist, mib):
    database(home, mib)
    with (dist / "journey.js").open("a", encoding="utf8") as file:
        file.write("""
;(() => {
  const observer = new MutationObserver(chooseLanguage);
  function chooseLanguage() {
    const group = document.querySelector('main form [role="radiogroup"]');
    const submit = group?.closest('form')?.querySelector('button[type="submit"]');
    if (!submit || !group.textContent.includes('English')) return;
    observer.disconnect();
    submit.click();
  }
  observer.observe(document.body, { childList: true, subtree: true });
  chooseLanguage();
})();
""")


def secondary(name, job, fixture, primary, evidence):
    target = fixture[0] / "project"
    with (fixture[0] / "secondary.json").open("w+b") as output:
        started = time.perf_counter()
        with win.suspended(name, job, fixture, "--open", str(target), output=output) as child:
            win.resume(child)
            win.clean_exit(child, 5000)
            evidence["secondaryExitMs"] = elapsed(started)
        output.seek(0)
        reply = json.load(output)
        evidence["activation"] = reply
        assert reply["status"] == "starting" and reply["pid"] == primary.pid, reply
    return target


def startup(scene, name, job, fixture, info, heavy, evidence):
    events = evidence["windowEvents"] = []
    target = None
    with win.visibility(info, events) as pump:
        deadline = time.perf_counter() + 90
        while True:
            pump()
            windows = win.windows(scene, info)
            if MAIN in windows and windows[MAIN][1]:
                break
            if heavy and not target and SPLASH in windows and windows[SPLASH][1]:
                target = secondary(name, job, fixture, info, evidence)
            if time.perf_counter() > deadline:
                raise TimeoutError(("main window", windows))
            time.sleep(0.002)
        wait_until("main window visibility event", lambda: (
            pump() or any(e["window"] == MAIN and e["visible"] for e in events)), timeout=3)
    assert SPLASH not in windows or not windows[SPLASH][1], windows
    assert not heavy or target, "no startup splash during SQLite backup"
    return target


def document(home, info, seen, target=None):
    def probe():
        assert KERNEL.WaitForSingleObject(info.process, 0) == 258, "desktop exited before readiness"
        try:
            doc = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            return None
        report = doc.get("settings", doc).get("desktopStability")
        if not report or report["documentId"] in seen:
            return None
        assert not report.get("error"), report
        if not report.get("ready") or (target and not report["opens"]):
            return None
        if target:
            assert [Path(path) for path in report["opens"]] == [target]
        return report

    report = wait_until("new, authenticated WebView2 document", probe, timeout=60)
    if target:
        uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True)) as db:
            def opened():
                rows = db.execute("SELECT workspace_root FROM projection_projects WHERE deleted_at IS NULL")
                matches = [root for root, in rows if Path(root).resolve() == target.resolve()]
                assert len(matches) <= 1, "one activation created duplicate projects"
                return len(matches) == 1

            wait_until("activated workspace in the project projection", opened, 15)
    seen.append(report["documentId"])
    return report


def usage(process):
    memory = process.memory_info()
    return dict(handles=process.num_handles(), rss=memory.rss, private=memory.private)


def cycle_windows(scene, info, count):
    samples = []
    for i in range(count):
        win.resize_main(scene, info, 1030 + i % 4 * 96, 730 + i % 3 * 48)
        win.post(scene, info, MAIN, 0x0112, 0xF020)  # SC_MINIMIZE
        wait_until("minimized", lambda: win.minimized(scene, info))
        win.post(scene, info, MAIN, 0x0112, 0xF120)  # SC_RESTORE
        wait_until("restored", lambda: not win.minimized(scene, info))
        sample = win.counters(info.process)
        assert sample["gdi"] > 0 and sample["user"] > 0
        samples.append({k: sample[k] for k in ("gdi", "user", "handles")})
    return samples


def sample(info, parent, backend):
    assert KERNEL.WaitForSingleObject(info.process, 15_000) == 258
    desktop_usage = usage(parent)
    server_usage = usage(backend)
    # Snapshot only at the boundaries. Sampling must not wake the application.
    sched_before = idle_threads.snapshot(parent.pid)
    cpu_before = backend.cpu_times()
    io_before = backend.io_counters()
    before = win.counters(info.process)
    started = time.perf_counter()
    assert KERNEL.WaitForSingleObject(info.process, 45_000) == 258
    duration = elapsed(started)
    after = win.counters(info.process)
    io_after = backend.io_counters()
    cpu_after = backend.cpu_times()
    server_delta = dict(cpuMs=round(1000 * (cpu_after.system - cpu_before.system +
                                          cpu_after.user - cpu_before.user), 4),
                        readBytes=io_after.read_bytes - io_before.read_bytes,
                        writeBytes=io_after.write_bytes - io_before.write_bytes,
                        handles=backend.num_handles() - server_usage["handles"])
    switches = idle_threads.compare(sched_before, idle_threads.snapshot(parent.pid))
    assert switches["stableCount"] > 0
    delta = {key: after[key] - value for key, value in before.items()}
    return dict(durationMs=duration, settleMs=15000, desktopPid=parent.pid, before=before,
                after=after, delta=delta, cpuMs=(delta["kernel100ns"] + delta["user100ns"]) / 10000,
                scheduling=switches, serverDelta=server_delta, desktopBefore=desktop_usage, serverBefore=server_usage,
                desktop=usage(parent), server=usage(backend))


def extension(args, evidence, stage, *paths):
    if stage in args.hooks:
        evidence[stage] = args.hooks[stage](*paths)


def browser(parent, home, tracked):
    # Native preview can retain a separate browser-profiles/private environment.
    # Only the main WebView2 instance and its renderer prove document recovery.
    roots, renderers = [], []
    for process in tracked:
        try:
            if not live(process) or process.name().lower() != "msedgewebview2.exe":
                continue
            argv = process.cmdline()
            if not win.isolated_profile(argv, home / "EBWebView"):
                continue
            if "--type=renderer" in argv:
                renderers.append(process)
            if process.parent() == parent and not any(a.startswith("--type=") for a in argv):
                roots.append(process)
        except psutil.NoSuchProcess:
            continue
    root, = roots
    assert any(root in renderer.parents() for renderer in renderers if live(renderer)), "no main renderer"
    return root


def exercise(args, fixture, evidence, idle):
    home = fixture[0]
    tracked = set()
    seen = evidence["documents"] = []
    evidence["shellDesktop"] = args.shell_desktop
    with win.isolated(args.shell_desktop) as (scene, name, job):
        with win.suspended(name, job, fixture) as info:
            parent = psutil.Process(info.pid)
            evidence["desktopPid"] = info.pid
            target = startup(scene, name, job, fixture, info, args.heavy_mib, evidence)
            report = document(home, info, seen, target)
            if target:
                evidence["forwardedWorkspace"] = report["opens"]
            record = runtime(home, report)
            track(parent, tracked)
            backend = psutil.Process(record["pid"])
            assert backend in tracked and backend.parent() == parent
            argv = backend.cmdline()
            assert Path(argv[argv.index("--home-dir") + 1]).samefile(home)
            assert Path(backend.exe()).resolve().is_relative_to((home.parent / "cache").resolve())
            evidence["serverPid"] = backend.pid
            extension(args, evidence, "before_tray", home)
            track(parent, tracked)
            evidence["initial"] = dict(desktop=usage(parent), server=usage(backend))
            if args.window_cycles:
                evidence["windowCycles"] = cycle_windows(scene, info, args.window_cycles)
            win.post(scene, info, MAIN, 0x0010)  # WM_CLOSE destroys the native frame
            wait_until("close to tray", lambda: MAIN not in win.windows(scene, info))
            if idle:
                evidence["idle"] = sample(info, parent, backend)
                assert MAIN not in win.windows(scene, info)
                if args.repeat_idle:
                    evidence["subsequentIdle"] = sample(info, parent, backend)
                    assert MAIN not in win.windows(scene, info)
            started = time.perf_counter()
            win.post(scene, info, TRAY, 0x8003, data=0x0202)  # WM_APP_TRAY_ICON / WM_LBUTTONUP
            wait_until("tray restore", lambda: win.windows(scene, info).get(MAIN, (0, False))[1])
            evidence["restoreWindowMs"] = elapsed(started)
            document(home, info, seen)
            evidence["restoreDocumentMs"] = elapsed(started)
            track(parent, tracked)
            victim = browser(parent, home, tracked)
            if args.crash_renderer:
                renderer = max((p for p in tracked if live(p) and victim in p.parents()
                                and "--type=renderer" in p.cmdline()
                                and win.isolated_profile(p.cmdline(), home / "EBWebView")),
                               key=lambda p: p.memory_info().private)
                evidence["killedRendererPid"] = renderer.pid
                started = time.perf_counter()
                win.crash_renderer(renderer, victim, home, job)
                restored = document(home, info, seen)
                evidence["rendererRecoveryMs"] = elapsed(started)
                assert live(backend) and runtime(home, restored)["pid"] == backend.pid
                track(parent, tracked)
                victim = browser(parent, home, tracked)
            evidence["killedWebViewPid"] = victim.pid
            started = time.perf_counter()
            win.crash_browser(victim, parent, home, job)
            recovered = document(home, info, seen)
            evidence["rebuildDocumentMs"] = elapsed(started)
            assert live(backend) and runtime(home, recovered)["pid"] == backend.pid
            assert win.windows(scene, info)[MAIN][1]
            track(parent, tracked)
            replacement = browser(parent, home, tracked)
            assert replacement != victim
            evidence["rebuiltWebViewPid"] = replacement.pid
            extension(args, evidence, "after_rebuild", home)
            evidence["recovered"] = dict(desktop=usage(parent), server=usage(backend))
            track(parent, tracked)
            quit_tray(scene, parent)
            if args.heavy_mib:
                evidence["quitConfirmation"] = answer_busy_quit(
                    scene, parent, confirm=True, permit_idle_exit=True)
            win.clean_exit(info, 60_000)
            evidence["exitCode"] = 0
        try:
            wait_until("descendants exited before Job cleanup", lambda: win.accounting(job)["active"] == 0, 15)
        except TimeoutError:
            evidence["job"] = win.accounting(job)
            evidence["survivors"] = [
                dict(pid=p.pid, name=p.name(), role=next(
                    (arg for arg in p.cmdline() if arg.startswith("--type=")), "main"))
                for p in tracked if live(p)
            ]
            raise
        evidence["job"] = win.accounting(job)
        evidence["survivors"] = [p.pid for p in tracked if live(p)]
        assert not evidence["survivors"]


def validate(home, evidence, heavy):
    assert not list(home.rglob("*.dmp")), "crash dump in isolated profile"
    log = (home / "logs/desktop.log").read_text("utf8", errors="replace")
    server = home / "server.log"
    assert not (home / "logs/crash-last.txt").exists()
    assert "panicked at" not in log
    if server.is_file():
        assert "panicked at" not in server.read_text("utf8", errors="replace")
    phases = [s for s in log.splitlines() if "server startup phase" in s and "heavy=true" in s]
    evidence["heavyStages"] = len(phases)
    shows = [event for event in evidence["windowEvents"] if event["visible"]]
    main = next(event["ms"] for event in shows if event["window"] == MAIN)
    evidence["mainMs"] = main
    splash = [e["ms"] for e in shows if e["window"] == SPLASH]
    evidence["splashMs"] = splash
    if heavy:
        assert phases and splash and splash[0] <= main
        assert evidence["secondaryExitMs"] < 100, evidence["secondaryExitMs"]
    elif not phases and main < 300:
        assert not splash and not any(e["window"] == "unknown" for e in shows), shows
        evidence["fastNoFlash"] = True
    else:
        evidence["fastNoFlash"] = None
    with closing(sqlite3.connect((home / "userdata/statev2.sqlite").as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]


def summary(rounds):
    # Compare identical points across fresh processes. Retain per-round values for trend review.
    count = max(1, len(rounds) // 4)
    resources = {}
    for owner in ("desktop", "server"):
        for metric in ("handles", "rss", "private"):
            values = [row["recovered"][owner][metric] for row in rounds]
            resources[f"{owner}.{metric}"] = dict(
                min=min(values), max=max(values), firstMedian=median(values[:count]),
                lastMedian=median(values[-count:]))
    return dict(rounds=len(rounds), fastNoFlashSamples=sum(row.get("fastNoFlash") is True for row in rounds),
                heavyStartupSamples=sum(bool(row.get("heavyStages")) for row in rounds),
                medianWindow=count, recovered=resources)


@contextmanager
def disposable(scratch):
    folder = tempfile.TemporaryDirectory(prefix="run-", dir=scratch)
    try:
        yield Path(folder.name)
    finally:
        # Windows may briefly retain image mappings after a failed job is terminated.
        deadline = time.monotonic() + 10
        while True:
            assert Path(folder.name).resolve().parent == scratch.resolve()
            try:
                folder.cleanup()
                break
            except PermissionError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.1)


def run(args):
    scratch = ROOT / ".tmp/desktopsoak"
    assert scratch.resolve().is_relative_to(ROOT)
    scratch.mkdir(exist_ok=True, parents=True)
    out = Path(tempfile.mkdtemp(prefix="result-", dir=scratch))
    print("Evidence", out, flush=True)
    completed = []
    for index in range(1, args.rounds + 1):
        evidence = dict(round=index, heavyMiB=args.heavy_mib, hooks=sorted(args.hooks.keys() & {
            "setup", "before_tray", "after_rebuild", "verify"}))
        with disposable(scratch) as tmp:
            fixture = prepare(tmp, args)
            home, _, _, dist = fixture
            shutil.copyfile(HERE / "desktop_stability.mjs", dist / "journey.js")
            if args.heavy_mib:
                prepare_activation(home, dist, args.heavy_mib)
            try:
                extension(args, evidence, "setup", home, dist)
                exercise(args, fixture, evidence, args.idle and index == 1)
                validate(home, evidence, args.heavy_mib)
                extension(args, evidence, "verify", home)
                evidence["passed"] = True
            finally:
                if not evidence.get("passed"):
                    for log in ("logs/desktop.log", "logs/crash-last.txt", "server.log"):
                        if (home / log).is_file():
                            shutil.copyfile(home / log, out / f"round-{index:02}-{Path(log).name}")
                path = out / f"round-{index:02}.json"
                path.write_text(json.dumps(evidence, indent=2), encoding="utf8")
                print(json.dumps(evidence), flush=True)
        completed.append(evidence)
    result = summary(completed)
    (out / "summary.json").write_text(json.dumps(result, indent=2), encoding="utf8")
    print(json.dumps(result), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("desktop", "server", "dist"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--window-cycles", type=int, default=0,
                        help="resize, minimize and restore the tracked desktop before closing to tray")
    parser.add_argument("--crash-renderer", action="store_true",
                        help="also force a tracked WebView2 renderer exit and require a fresh authenticated document")
    parser.add_argument("--heavy-mib", type=int, default=0)
    parser.add_argument("--idle", action="store_true", help="measure desktop after first close for 15 + 45 seconds")
    parser.add_argument("--repeat-idle", action="store_true",
                        help="record a second independent idle sample after deferred maintenance")
    parser.add_argument("--shell-desktop", action="store_true",
                        help="show the isolated test window on the current desktop for Explorer tray support")
    parser.add_argument("--extension", type=Path)
    args = parser.parse_args()
    if os.name != "nt" or not __debug__ or args.rounds < 1 or args.heavy_mib < 0 or args.window_cycles < 0:
        parser.error("Windows, enabled assertions, positive rounds and nonnegative MiB required")
    for path in (args.desktop, args.server, args.dist, args.extension):
        if path and not path.resolve(strict=True).is_relative_to(ROOT):
            parser.error("fixture inputs must be inside this checkout")
    args.hooks = runpy.run_path(str(args.extension)) if args.extension else {}
    run(args)
