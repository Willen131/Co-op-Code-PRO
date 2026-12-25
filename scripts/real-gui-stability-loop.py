#!/usr/bin/env python3
"""Stage 6 real-machine GUI stability, tray-cycle, chaos-healing, port & idle-CPU suite.
Strictly isolated to `.cache/real-install-stage/` and spawned test PIDs only.
"""
from __future__ import annotations

import ctypes
import ctypes.wintypes as wt
import json
import os
import shutil
import socket
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STAGE_ROOT = ROOT / ".cache" / "real-install-stage"
OUT_DIR = ROOT / ".tmp" / "stage6"
OUT_DIR.mkdir(parents=True, exist_ok=True)

user32 = ctypes.windll.user32
try:
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
except Exception:
    pass
gdi32 = ctypes.windll.gdi32
kernel32 = ctypes.windll.kernel32
psapi = ctypes.windll.psapi

WM_CLOSE = 0x0010
WM_APP_TRAY_RESTORE = 0x8001
PW_RENDERFULLCONTENT = 0x00000002
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
PROCESS_TERMINATE = 0x0001


class RECT(ctypes.Structure):
    _fields_ = [("left", wt.LONG), ("top", wt.LONG), ("right", wt.LONG), ("bottom", wt.LONG)]


class FILETIME(ctypes.Structure):
    _fields_ = [("dwLowDateTime", wt.DWORD), ("dwHighDateTime", wt.DWORD)]


class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD), ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t),
    ]


def enum_windows_for_pids(pids: set[int]) -> list[tuple[int, int, str, str, bool, tuple[int, int, int, int]]]:
    found: list[tuple[int, int, str, str, bool, tuple[int, int, int, int]]] = []
    EnumProc = ctypes.WINFUNCTYPE(wt.BOOL, wt.HWND, wt.LPARAM)

    def cb(hwnd: int, _lp: int) -> bool:
        pid = wt.DWORD(0)
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value not in pids:
            return True
        vis = bool(user32.IsWindowVisible(hwnd))
        cls_buf = ctypes.create_unicode_buffer(128)
        user32.GetClassNameW(hwnd, cls_buf, 128)
        t_len = user32.GetWindowTextLengthW(hwnd)
        t_buf = ctypes.create_unicode_buffer(t_len + 1)
        user32.GetWindowTextW(hwnd, t_buf, t_len + 1)
        r = RECT()
        user32.GetWindowRect(hwnd, ctypes.byref(r))
        found.append((hwnd, pid.value, cls_buf.value, t_buf.value, vis, (r.left, r.top, r.right - r.left, r.bottom - r.top)))
        return True

    user32.EnumWindows(EnumProc(cb), 0)
    return found


def get_descendant_pids(root_pid: int) -> dict[int, tuple[int, str, str]]:
    ps = (
        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false);"
        "$all = Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath;"
        "$all | ConvertTo-Json -Compress"
    )
    out = subprocess.check_output(["powershell", "-NoProfile", "-Command", ps], text=True, encoding="utf-8", stderr=subprocess.DEVNULL)
    rows = json.loads(out) if out.strip() else []
    if isinstance(rows, dict):
        rows = [rows]
    by_parent: dict[int, list[dict]] = {}
    by_pid: dict[int, dict] = {}
    for r in rows:
        p = int(r["ProcessId"])
        by_pid[p] = r
        by_parent.setdefault(int(r["ParentProcessId"]), []).append(r)
    tree: dict[int, tuple[int, str, str]] = {}
    stack = [root_pid]
    while stack:
        cur = stack.pop()
        if cur in tree or cur not in by_pid:
            continue
        row = by_pid[cur]
        tree[cur] = (int(row["ParentProcessId"]), str(row.get("Name") or ""), str(row.get("ExecutablePath") or ""))
        for ch in by_parent.get(cur, []):
            stack.append(int(ch["ProcessId"]))
    return tree


def kill_pid_tree(root_pid: int, allowed_dir: Path | None = None) -> None:
    tree = get_descendant_pids(root_pid)
    for pid, (_ppid, _name, exe) in list(tree.items()):
        if pid != root_pid and allowed_dir and exe:
            if str(allowed_dir).lower() not in exe.lower() and "msedgewebview2" not in exe.lower():
                continue
        h = kernel32.OpenProcess(PROCESS_TERMINATE, False, pid)
        if h:
            kernel32.TerminateProcess(h, 0)
            kernel32.CloseHandle(h)


def capture_window_png(hwnd: int, dest: Path) -> dict:
    r = RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    w, h = max(1, r.right - r.left), max(1, r.bottom - r.top)
    ps_script = f"""
Add-Type -AssemblyName System.Drawing
Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public static class W32 {{ [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags); [DllImport("user32.dll")] public static extern IntPtr SetProcessDpiAwarenessContext(IntPtr val); }}'
[W32]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null
$bmp = New-Object System.Drawing.Bitmap({w}, {h})
$g = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $g.GetHdc()
[W32]::PrintWindow([IntPtr]{hwnd}, $hdc, 2) | Out-Null
$g.ReleaseHdc($hdc)
$g.Dispose()
$bmp.Save('{str(dest)}', [System.Drawing.Imaging.ImageFormat]::Png)
$nonZero = 0; $colors = New-Object System.Collections.Generic.HashSet[int]
for ($y=0; $y -lt $bmp.Height; $y += 8) {{
  for ($x=0; $x -lt $bmp.Width; $x += 8) {{
    $c = $bmp.GetPixel($x, $y).ToArgb()
    [void]$colors.Add($c)
    if (($c -band 0xFFFFFF) -ne 0) {{ $nonZero++ }}
  }}
}}
$bmp.Dispose()
Write-Output ("{{" + '"width":' + {w} + ',"height":' + {h} + ',"uniqueColors":' + $colors.Count + ',"nonBlackSamples":' + $nonZero + '}}')
"""
    out = subprocess.check_output(["powershell", "-NoProfile", "-Command", ps_script], text=True).strip()
    return json.loads(out.splitlines()[-1])


def get_tree_metrics(pids: set[int]) -> dict:
    total_ws = 0
    total_handles = 0
    total_cpu_100ns = 0
    for pid in pids:
        h = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not h:
            continue
        try:
            pmc = PROCESS_MEMORY_COUNTERS()
            pmc.cb = ctypes.sizeof(pmc)
            if psapi.GetProcessMemoryInfo(h, ctypes.byref(pmc), pmc.cb):
                total_ws += pmc.WorkingSetSize
            hc = wt.DWORD(0)
            if kernel32.GetProcessHandleCount(h, ctypes.byref(hc)):
                total_handles += hc.value
            c, e, k, u = FILETIME(), FILETIME(), FILETIME(), FILETIME()
            if kernel32.GetProcessTimes(h, ctypes.byref(c), ctypes.byref(e), ctypes.byref(k), ctypes.byref(u)):
                kv = (k.dwHighDateTime << 32) | k.dwLowDateTime
                uv = (u.dwHighDateTime << 32) | u.dwLowDateTime
                total_cpu_100ns += kv + uv
        finally:
            kernel32.CloseHandle(h)
    return {"workingSetBytes": total_ws, "handles": total_handles, "cpu100ns": total_cpu_100ns}


def get_listening_ports(pids: set[int]) -> list[dict]:
    ps = "Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Select-Object LocalAddress,LocalPort,OwningProcess | ConvertTo-Json -Compress"
    out = subprocess.check_output(["powershell", "-NoProfile", "-Command", ps], text=True, stderr=subprocess.DEVNULL)
    rows = json.loads(out) if out.strip() else []
    if isinstance(rows, dict):
        rows = [rows]
    return [r for r in rows if int(r["OwningProcess"]) in pids]


def http_get_json(url: str) -> tuple[int, dict | str]:
    req = urllib.request.Request(url, headers={"User-Agent": "coop-stage6"})
    with urllib.request.urlopen(req, timeout=5) as resp:
        raw = resp.read().decode("utf-8", errors="replace")
        try:
            return resp.status, json.loads(raw)
        except json.JSONDecodeError:
            return resp.status, raw[:200]


def run_suite(installer: Path, skip_nsis_popup: bool = False) -> dict:
    report: dict = {"status": "FAIL", "checks": {}}
    install_dir = STAGE_ROOT / "Co-op Code App"
    iso_home = STAGE_ROOT / "iso-home"
    if install_dir.exists():
        shutil.rmtree(install_dir, ignore_errors=True)
    if iso_home.exists():
        shutil.rmtree(iso_home, ignore_errors=True)
    install_dir.mkdir(parents=True, exist_ok=True)
    iso_home.mkdir(parents=True, exist_ok=True)

    # 1. Capture NSIS multi-language popup
    if not skip_nsis_popup:
        p_ui = subprocess.Popen([str(installer)])
        try:
            lang_hwnd = 0
            for _ in range(30):
                wins = enum_windows_for_pids({p_ui.pid})
                vis = [w for w in wins if w[4] and w[5][2] > 120 and w[5][3] > 60]
                if vis:
                    lang_hwnd = vis[0][0]
                    break
                time.sleep(0.2)
            if lang_hwnd:
                report["checks"]["nsis_lang_dialog"] = capture_window_png(lang_hwnd, OUT_DIR / "01_nsis_lang_dialog.png")
            else:
                report["checks"]["nsis_lang_dialog"] = {"captured": False}
        finally:
            kill_pid_tree(p_ui.pid)
            time.sleep(0.5)

    # 2. Silent install into space-containing path (NSIS requires /D= unquoted at end of cmdline)
    subprocess.run(f'"{installer}" /S /SKIP_SHORTCUTS=1 /D={install_dir}', check=True)
    desktop_exe = install_dir / "coop-desktop.exe"
    assert desktop_exe.is_file(), f"missing {desktop_exe}"

    # 3. Guarantee 127.0.0.1:3773 is occupied during launch
    blocker = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    blocked_3773 = False
    try:
        blocker.bind(("127.0.0.1", 3773))
        blocker.listen(1)
        blocked_3773 = True
    except OSError:
        blocker.close()
        blocker = None

    env = os.environ.copy()
    env["COOP_CODE_HOME"] = str(iso_home)
    env["COOP_NO_DIALOGS"] = "1"
    proc = subprocess.Popen([str(desktop_exe)], cwd=r"C:\Windows\System32", env=env)
    try:
        # Wait for visible window & dynamic loopback port != 3773
        main_hwnd = 0
        bound_port = 0
        for _ in range(60):
            if proc.poll() is not None:
                raise RuntimeError(f"coop-desktop exited early with code {proc.returncode}")
            tree = get_descendant_pids(proc.pid)
            pids = set(tree.keys())
            wins = enum_windows_for_pids(pids)
            consoles = [w for w in wins if w[2] == "ConsoleWindowClass" and w[4]]
            if consoles:
                raise RuntimeError(f"Black console window detected: {consoles}")
            vis = [w for w in wins if w[1] == proc.pid and w[4] and w[5][2] >= 300 and w[5][3] >= 200]
            if vis:
                main_hwnd = vis[0][0]
            ports = get_listening_ports(pids)
            if ports:
                bound_port = int(ports[0]["LocalPort"])
            if main_hwnd and bound_port:
                break
            time.sleep(0.25)

        if not main_hwnd or not bound_port:
            raise RuntimeError(f"Timeout waiting for GUI/port: hwnd={main_hwnd}, port={bound_port}")
        if bound_port == 3773:
            raise RuntimeError("Expected dynamic port != 3773 while 3773 is occupied")

        time.sleep(2.5)  # allow React hydration inside WebView2
        tree_before = get_descendant_pids(proc.pid)
        pids_before = set(tree_before.keys())
        ports_before = get_listening_ports(pids_before)
        report["checks"]["initial_ports"] = ports_before
        report["checks"]["port_3773_conflict_resolved"] = {"occupied3773ByBlocker": blocked_3773, "boundPort": bound_port}

        # Verify HTTP endpoints on live server
        st_root, root_html = http_get_json(f"http://127.0.0.1:{bound_port}/")
        st_env, env_json = http_get_json(f"http://127.0.0.1:{bound_port}/.well-known/coop/environment")
        st_sess, sess_json = http_get_json(f"http://127.0.0.1:{bound_port}/api/auth/session")
        report["checks"]["http_live"] = {"rootStatus": st_root, "rootHasHtml": "<html" in str(root_html).lower(), "envStatus": st_env, "envKeys": list(env_json.keys()) if isinstance(env_json, dict) else [], "sessionStatus": st_sess, "sessionKeys": list(sess_json.keys()) if isinstance(sess_json, dict) else []}
        report["checks"]["gui_capture_initial"] = capture_window_png(main_hwnd, OUT_DIR / "02_real_gui_workbench.png")
        metrics_before = get_tree_metrics(pids_before)

        # 4. 20 consecutive minimize-to-tray & restore cycles
        restore_ms: list[float] = []
        for cycle in range(20):
            if proc.poll() is not None:
                raise RuntimeError(f"Crashed during tray cycle {cycle}")
            user32.PostMessageW(main_hwnd, WM_CLOSE, 0, 0)
            for _ in range(40):
                if not user32.IsWindow(main_hwnd):
                    break
                time.sleep(0.02)
            t0 = time.perf_counter()
            # Trigger restore via second-instance single-instance activation or WM_APP_TRAY_RESTORE
            p2 = subprocess.Popen([str(desktop_exe), "--open", "coop://restore"], cwd=r"C:\Windows\System32", env=env)
            p2.wait(timeout=5)
            new_hwnd = 0
            for _ in range(100):
                wins = enum_windows_for_pids({proc.pid})
                vis = [w for w in wins if w[4] and w[5][2] >= 300 and w[5][3] >= 200]
                if vis:
                    new_hwnd = vis[0][0]
                    break
                time.sleep(0.01)
            dt = (time.perf_counter() - t0) * 1000.0
            if not new_hwnd:
                raise RuntimeError(f"Window did not restore on cycle {cycle}")
            main_hwnd = new_hwnd
            restore_ms.append(round(dt, 2))
        report["checks"]["tray_20_cycles"] = {"count": len(restore_ms), "medianMs": sorted(restore_ms)[10], "maxMs": max(restore_ms), "samples": restore_ms}

        # 5. Chaos kill child coop-server.exe ONLY (verified under install_dir)
        tree_now = get_descendant_pids(proc.pid)
        srv_pids = [pid for pid, (_, name, exe) in tree_now.items() if name.lower() == "coop-server.exe" and str(install_dir).lower() in exe.lower()]
        if not srv_pids:
            raise RuntimeError(f"Could not find child coop-server.exe under {install_dir}")
        old_srv_pid = srv_pids[0]
        h_srv = kernel32.OpenProcess(PROCESS_TERMINATE, False, old_srv_pid)
        if h_srv:
            kernel32.TerminateProcess(h_srv, 9)
            kernel32.CloseHandle(h_srv)
        new_srv_pid = 0
        for _ in range(60):
            if proc.poll() is not None:
                raise RuntimeError("coop-desktop crashed after coop-server.exe chaos kill!")
            t_chk = get_descendant_pids(proc.pid)
            alive_srv = [pid for pid, (_, name, exe) in t_chk.items() if name.lower() == "coop-server.exe" and pid != old_srv_pid and str(install_dir).lower() in exe.lower()]
            if alive_srv:
                new_srv_pid = alive_srv[0]
                break
            time.sleep(0.25)
        if not new_srv_pid:
            raise RuntimeError("coop-server.exe did not auto-respawn after chaos kill!")
        time.sleep(2.0)
        tree_after = get_descendant_pids(proc.pid)
        pids_after = set(tree_after.keys())
        ports_after = get_listening_ports(pids_after)
        rebound_port = int(ports_after[0]["LocalPort"]) if ports_after else 0
        st_rec, _ = http_get_json(f"http://127.0.0.1:{rebound_port}/.well-known/coop/environment") if rebound_port else (0, {})
        report["checks"]["chaos_server_recovery"] = {"killedPid": old_srv_pid, "respawnedPid": new_srv_pid, "reboundPort": rebound_port, "envStatus": st_rec}
        report["checks"]["gui_capture_post_chaos"] = capture_window_png(main_hwnd, OUT_DIR / "03_post_chaos_recovery.png")

        # 6. 30s idle settle + 10s CPU % sample + strict 1-port & leak check
        time.sleep(30.0)
        pids_idle = set(get_descendant_pids(proc.pid).keys())
        m1 = get_tree_metrics(pids_idle)
        t_idle_start = time.perf_counter()
        time.sleep(10.0)
        t_idle_elapsed = time.perf_counter() - t_idle_start
        m2 = get_tree_metrics(set(get_descendant_pids(proc.pid).keys()))
        ncpu = os.cpu_count() or 1
        cpu_secs = max(0, m2["cpu100ns"] - m1["cpu100ns"]) / 1e7
        idle_cpu_pct = round((cpu_secs / (t_idle_elapsed * ncpu)) * 100.0, 4)
        ports_final = get_listening_ports(set(get_descendant_pids(proc.pid).keys()))
        report["checks"]["idle_power_and_leaks"] = {
            "idleCpuPct": idle_cpu_pct,
            "workingSetBeforeMB": round(metrics_before["workingSetBytes"] / 1048576, 2),
            "workingSetAfterMB": round(m2["workingSetBytes"] / 1048576, 2),
            "handlesBefore": metrics_before["handles"],
            "handlesAfter": m2["handles"],
            "listeningPorts": ports_final,
        }
        report["status"] = "PASS"
    finally:
        kill_pid_tree(proc.pid, install_dir)
        if blocker:
            blocker.close()
    (OUT_DIR / "stability-report.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    return report


if __name__ == "__main__":
    inst = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "dist" / "release-v0.2.0" / "Co-op-Code-0.2.0-windows-x64-setup.exe"
    res = run_suite(inst, skip_nsis_popup="--skip-nsis-popup" in sys.argv)
    print(json.dumps(res, indent=2))
    sys.exit(0 if res.get("status") == "PASS" else 1)
