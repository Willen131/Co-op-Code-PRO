"""PTY, host telemetry and native preview extension for the combined desktop journey.

Call setup after combined.setup. Its first document must await window.runDesktopPanels()
once the combined thread is ready. Run before_tray after the combined command gates.
"""
import ctypes as c
from ctypes import wintypes as w
import json
from pathlib import Path
import shutil
import subprocess
import time

import psutil

from desktop import ENUMPROC, HERE, KERNEL, USER, window_info
from desktop_win32 import checked, isolated_profile, window_class
from detached import live, track, wait_until


def setup(home, dist):
    node = shutil.which("node.exe")
    assert node, "Node.js is required for the PTY fixture"
    worker = home / "desktop_panels_worker.mjs"
    shutil.copyfile(HERE / worker.name, worker)
    fixture = dict(workspace=str(home / "project"),
                   command=subprocess.list2cmdline([str(Path(node).resolve(strict=True)), str(worker)]))
    driver = (HERE / "desktop_panels.mjs").read_text("utf-8-sig")
    with (dist / "journey.js").open("a", encoding="utf8") as script:
        script.write("\n;\n" + driver.replace("DESKTOP_PANELS_FIXTURE", json.dumps(fixture)))


def children(hwnd, kind):
    USER.EnumChildWindows.argtypes = [w.HWND, ENUMPROC, w.LPARAM]
    found = []

    @ENUMPROC
    def collect(handle, _):
        if window_class(handle) == kind:
            pid = w.DWORD()
            USER.GetWindowThreadProcessId(w.HWND(handle), c.byref(pid))
            found.append((handle, pid.value))
        return True

    USER.EnumChildWindows(hwnd, collect, 0)
    return found


def click(home, parent, tracked):
    # Like preview-journey/desktop_design.py, address only the tracked guest's
    # live WebView2 widget. The picker rejects untrusted JavaScript click events.
    scene = checked(USER.GetThreadDesktop(KERNEL.GetCurrentThreadId()))
    main, = window_info(scene, parent.pid)
    assert main["visible"] and not main["minimized"] and live(parent)
    (guest, owner), = children(main["hwnd"], "CoopBrowserSurface")
    assert owner == parent.pid
    renderer = "Chrome_RenderWidgetHostHWND"
    (hwnd, pid), = children(guest, renderer)
    browser, = [p for p in tracked if p.pid == pid and live(p)]
    assert browser.name().lower() == "msedgewebview2.exe"
    assert isolated_profile(browser.cmdline(), home / "browser-profiles/private")
    rect = w.RECT()
    checked(USER.GetClientRect(w.HWND(hwnd), c.byref(rect)))
    assert rect.right > 0 and rect.bottom > 0
    x, y = round(rect.right * 140 / 700), round(rect.bottom * 120 / 420)
    for message, buttons in ((0x0200, 0), (0x0201, 1), (0x0202, 0)):
        assert live(browser) and (hwnd, pid) in children(guest, renderer)
        checked(USER.PostMessageW(hwnd, message, buttons, x | (y << 16)))
    return guest


def read_report(home, parent, step):
    last = None

    def probe():
        nonlocal last
        assert live(parent), "desktop exited during panel verification"
        try:
            doc = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
        except (FileNotFoundError, PermissionError, json.JSONDecodeError):
            return None
        report = doc.get("settings", doc).get("desktopPanels")
        if not report:
            return None
        if report["step"] != last:
            last = report["step"]
            print("Panels", last, flush=True)
        assert last != "failed", report
        return report if last == step else None

    return wait_until(f"panel step {step}", probe, timeout=60)


def before_tray(home):
    record = json.loads((home / "userdata/server-runtime.json").read_text("utf8"))
    server = psutil.Process(record["pid"])
    parent = server.parent()
    assert parent and parent.parent() == psutil.Process()
    assert Path(parent.exe()).samefile(home.parent / "coop-desktop.exe")
    cmd = parent.cmdline()
    assert Path(cmd[cmd.index("--home-dir") + 1]).samefile(home)
    report = read_report(home, parent, "picking")
    tracked = set()
    track(parent, tracked)
    shell, worker = psutil.Process(report["shellPid"]), psutil.Process(report["workerPid"])
    assert {server, shell, worker} <= tracked and server in shell.parents()
    assert shell.name().lower() == "cmd.exe" and worker.parent() == shell
    assert Path(worker.cmdline()[1]).samefile(home / "desktop_panels_worker.mjs")
    assert report["activity"] == ["running", "approval"]
    started = time.perf_counter()
    guest = click(home, parent, tracked)
    result = read_report(home, parent, "finished")
    assert result["shellPid"] == shell.pid and result["workerPid"] == worker.pid
    assert result["activity"] == ["running", "approval", "completed"]
    assert result["selector"] == "#primary" and result["component"] == "ActionButton"
    sample = result["resources"]
    assert sample["cpuCount"] > 0 and sample["sampledAt"] > 0
    assert 0 <= sample["cpuUtilization"] <= 1
    assert 0 <= sample["availableMemoryBytes"] <= sample["totalMemoryBytes"] > 0
    _, remaining = psutil.wait_procs([worker, shell], timeout=10)
    assert not remaining, remaining
    wait_until("preview surface teardown", lambda: not USER.IsWindow(w.HWND(guest)), timeout=10)
    result["clickThroughCleanupMs"] = round((time.perf_counter() - started) * 1000)
    (home / "panels-summary.json").write_text(json.dumps(result), "utf8")
    return result


def verify(home):
    result = json.loads((home / "panels-summary.json").read_text("utf8"))
    assert result["step"] == "finished"
    return result
