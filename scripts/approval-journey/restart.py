"""Exercise same-port and fallback-port desktop recovery in a private Win32 desktop.

python -B scripts/approval-journey/restart.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist
"""
import argparse
from contextlib import closing
import ctypes as c
from ctypes import wintypes as w
import html
import json
from pathlib import Path
import shutil
import socket
import sqlite3
import time

import psutil

from desktop import HERE, KERNEL, prepare
from detached import check_server, launch, live, progress, quit_tray, run, runtime, track, webviews


def prepare_fixture(folder, args):
    home, app, server, dist = prepare(folder, args)
    index = dist / "index.html"
    source = index.read_text("utf8")
    assert source.count('<script src="/journey.js">') == 1
    workspace = html.escape(str(home / "project"))
    index.write_text(source.replace(
        '<script src="/journey.js">',
        f'<script src="/journey.js" data-workspace="{workspace}">'
    ), encoding="utf8")
    shutil.copyfile(HERE / "restart.mjs", dist / "journey.js")
    return home, app, server, dist


def crash(process, created):
    # Pin the process through both verification and termination, even if the
    # runtime file changes or Windows recycles the PID during a restart.
    KERNEL.OpenProcess.argtypes = [w.DWORD, w.BOOL, w.DWORD]
    KERNEL.OpenProcess.restype = w.HANDLE
    KERNEL.GetProcessTimes.argtypes = [w.HANDLE] + [c.POINTER(w.FILETIME)] * 4
    handle = KERNEL.OpenProcess(0x00101001, False, process.pid)  # SYNCHRONIZE | QUERY_LIMITED | TERMINATE
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        times = [w.FILETIME() for _ in range(4)]
        if not KERNEL.GetProcessTimes(handle, *(c.byref(t) for t in times)):
            raise c.WinError(c.get_last_error())
        assert created == (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime
        assert live(process)
        if not KERNEL.TerminateProcess(handle, 99):
            raise c.WinError(c.get_last_error())
        assert KERNEL.WaitForSingleObject(handle, 5000) == 0
    finally:
        KERNEL.CloseHandle(handle)


def exercise(scene, name, fixture, tracked, handles):
    home, _, server, _ = fixture
    info = launch(name, *fixture)
    handles.append(info)
    parent = psutil.Process(info.pid)
    tracked.add(parent)
    documents, sessions, generations = set(), set(), []
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as occupied:
        for index in range(3):
            report = progress(home, info, f"ready{index}", field="restartJourney")
            elapsed = round((time.monotonic() - start) * 1000) if index else None
            assert live(parent) and report["generation"] == index and report["authorized"]
            assert report["session"] not in sessions and report["documentId"] not in documents
            sessions.add(report["session"])
            documents.add(report["documentId"])
            track(parent, tracked)
            webviews({p for p in tracked if live(p)}, home)
            record = runtime(home, report)
            backend = psutil.Process(record["pid"])
            assert backend in tracked and backend.ppid() == parent.pid
            check_server(backend, home, server, record)
            port = record["port"]
            if index:
                assert report["topology"] is True
                previous = generations[-1]
                assert previous["created"] != record["processCreationTime"]
                assert (port == previous["port"]) == (index == 1)
            generations.append(dict(pid=backend.pid, created=record["processCreationTime"],
                                    port=port, crashToUiAndRpcMs=elapsed,
                                    revokedTicketStatus=report.get("revokedStatus")))
            if index == 2:
                assert occupied.getsockname() == ("127.0.0.1", generations[1]["port"])
                break
            assert report["revokedStatus"] == 401
            start = time.monotonic()
            crash(backend, record["processCreationTime"])
            if index == 1:
                # No listener, no accepts, no token handling. Just reserve the
                # retired port during the supervisor's normal restart backoff.
                occupied.bind(("127.0.0.1", port))
    quit_tray(scene, parent)
    assert KERNEL.WaitForSingleObject(info.process, 60000) == 0, "Quit timed out"
    code = w.DWORD()
    assert KERNEL.GetExitCodeProcess(info.process, c.byref(code)) and code.value == 0
    _, remaining = psutil.wait_procs(list(tracked), timeout=15)
    if remaining:
        report = dict(generations=generations, survivors=[p.pid for p in remaining],
                      runtimeRecord=(home / "userdata/server-runtime.json").is_file())
        if backend in remaining and live(backend):
            try:
                report["backendSockets"] = sorted(s.status for s in backend.net_connections("tcp"))
                uri = (home / "userdata/statev2.sqlite").as_uri() + "?mode=ro"
                with closing(sqlite3.connect(uri, uri=True)) as db:
                    report["runCounts"] = dict(db.execute(
                        "SELECT status, count(*) FROM orchestration_v2_projection_runs GROUP BY status"))
            except (psutil.Error, sqlite3.Error) as error:
                report["diagnosticError"] = type(error).__name__
        print(json.dumps(report), flush=True)
    assert not remaining, remaining
    print(json.dumps(dict(generations=generations, exitCode=code.value, survivingChildren=[])), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("desktop", "server", "dist"):
        parser.add_argument(arg, type=Path)
    run(parser.parse_args(), prepare_fixture, exercise)
