"""Real WebView2 preview and desktopBridge on a private Windows desktop.

python -B scripts/preview-journey/desktop_design.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import json
from pathlib import Path
import sys
import time

import psutil

from design_mode import fixture

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "approval-journey"))
from desktop import ENUMPROC, KERNEL, USER, prepare, window_info
from detached import launch, live, progress, quit_tray, run, track


# This driver is only installed in the temporary copy of the shipped SPA.
DRIVER = r"""
(async () => {
  const bridge = window.desktopBridge;
  const preview = bridge.preview;
  const tab = "journey-design";
  const report = {platform: bridge.getClientPlatform(), dpr: devicePixelRatio};
  async function mark(step) {
    report.step = step;
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({...settings, desktopDesign: report});
  }
  try {
    await mark("bridge");
    const url = FIXTURE + "?token=query-secret#hash-secret";
    const loaded = new Promise((resolve, reject) => {
      const stop = preview.onStateChange((id, state) => {
        if (id !== tab || !state.navStatus?.url?.startsWith(FIXTURE)) return;
        stop();
        if (state.navStatus.code) reject(Error("Navigation failed " + state.navStatus.code));
        else resolve();
      });
    });
    await preview.createTab(tab, {nativeSlot:true, profileId:"incognito", zoomFactor:1});
    await preview.nativeSurface.setBounds(tab, {x:60, y:80, width:700, height:420},
                                           true, 0, 1, devicePixelRatio);
    await mark("created");
    await preview.navigate(tab, url);
    await loaded;
    await mark("loaded");
    const first = preview.pickElement(tab);
    // Capture is another operation on the same live surface. Its completion
    // proves that the pending picker did not block the controller.
    const shot = await preview.captureScreenshot(tab);
    report.pngBytes = shot.sizeBytes;
    await preview.cancelPickElement(tab);
    if ((await first) !== null) throw Error("Cancellation must resolve the initial picker to null");
    report.cancelled = true;
    const pick = preview.pickElement(tab);
    await mark("picking");
    const result = await pick;
    if (result?.submission !== "attach") throw Error("Unexpected submission type");
    const annotation = result.annotation;
    if (annotation.elements.length !== 1) throw Error("Expected one target");
    if (JSON.stringify(annotation).includes("-secret")) throw Error("Unsanitized target");
    const {element} = annotation.elements[0];
    Object.assign(report, {selector:element.selector, component:element.componentName,
                           pageUrl:annotation.pageUrl, frames:element.stack.length});
    await preview.closeTab(tab);
    await mark("picked");
  } catch (e) {
    report.error = String(e.message).slice(0, 180);
    await mark("failed");
  }
})();
"""


def children(hwnd):
    windows = []
    USER.EnumChildWindows.argtypes = [w.HWND, ENUMPROC, w.LPARAM]

    @ENUMPROC
    def collect(handle, _):
        child = w.HWND(handle)
        name, owner, rect = c.create_unicode_buffer(128), w.DWORD(), w.RECT()
        USER.GetClassNameW(child, name, len(name))
        USER.GetWindowThreadProcessId(child, c.byref(owner))
        USER.GetClientRect(child, c.byref(rect))
        windows.append((handle, name.value, owner.value, rect.right, rect.bottom))
        return True

    USER.EnumChildWindows(hwnd, collect, 0)
    return windows


def click_surface(scene, parent, tracked):
    main, = window_info(scene, parent.pid)
    assert main["visible"] and not main["minimized"] and live(parent)
    guest, = [item for item in children(main["hwnd"])
              if item[1] == "CoopBrowserSurface" and item[2] == parent.pid]
    descendants = children(guest[0])
    print(json.dumps(dict(surface=guest, windows=descendants)), flush=True)
    render, = [item for item in descendants if item[1] == "Chrome_RenderWidgetHostHWND"]
    hwnd, _, pid, width, height = render
    owner, = [p for p in tracked if p.pid == pid and live(p)]
    assert width > 0 and height > 0
    x, y = round(width * 140 / 700), round(height * 120 / 420)
    for message, buttons in [(0x0200, 0), (0x0201, 1), (0x0202, 0)]:
        assert live(owner) and render in children(guest[0])
        if not USER.PostMessageW(hwnd, message, buttons, x | (y << 16)):
            raise c.WinError(c.get_last_error())


def scenario(scene, name, setup, tracked, handles):
    home, _, _, dist = setup
    with fixture(home) as (url, expect):
        (dist / "journey.js").write_text(DRIVER.replace("FIXTURE", json.dumps(url)), "utf8")
        info = launch(name, *setup)
        handles.append(info)
        parent = psutil.Process(info.pid)
        tracked.add(parent)
        report = progress(home, info, "picking", "desktopDesign")
        assert report["platform"] == "win32" and report["cancelled"] and report["pngBytes"] > 100
        expect("ready")
        expect("overlay")
        expect("overlay")
        track(parent, tracked)
        renderers = [p for p in tracked if live(p) and p.name().lower() == "msedgewebview2.exe"
                     and "--type=renderer" in p.cmdline()]
        assert len(renderers) >= 2
        assert all(any(str(home).lower() in a.lower() for a in p.cmdline()) for p in renderers)
        began = time.monotonic()
        click_surface(scene, parent, tracked)
        result = progress(home, info, "picked", "desktopDesign")
        elapsed = round((time.monotonic() - began) * 1000)
        assert result["pageUrl"] == url and result["selector"] == "#primary"
        assert result["component"] == "ActionButton" and 0 < result["frames"] <= 16
        track(parent, tracked)
        quit_tray(scene, parent)
        assert KERNEL.WaitForSingleObject(info.process, 60000) == 0
        code = w.DWORD()
        assert KERNEL.GetExitCodeProcess(info.process, c.byref(code)) and code.value == 0
        _, remaining = psutil.wait_procs(list(tracked), timeout=15)
        assert not remaining, remaining
        print(json.dumps(dict(webview2Renderers=len(renderers), clickToResultMs=elapsed,
                              cancellation=True, exitCode=code.value, survivingChildren=[])))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("desktop", "server", "dist"):
        parser.add_argument(arg, type=Path)
    run(parser.parse_args(), prepare, scenario)
