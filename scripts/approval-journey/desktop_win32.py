"""Win32 isolation, startup visibility events and counters for desktop_stability."""
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import msvcrt
import os
from pathlib import Path
import secrets
import shutil
import subprocess
import time

import psutil

from desktop import ENUMPROC, KERNEL, USER, ProcessInfo, StartupInfo

SPLASH = "CoopCodeStartupSplashWindow"
MAIN = "CoopCodeNativeHostWindow"
TRAY = "CoopCodeTrayHostWindow"
SHOW, HIDE = 0x8002, 0x8003
EVENT = c.WINFUNCTYPE(None, w.HANDLE, w.DWORD, w.HWND, w.LONG, w.LONG, w.DWORD, w.DWORD)


class IoCounters(c.Structure):
    _fields_ = [(name, c.c_ulonglong) for name in (
        "reads", "writes", "other", "readBytes", "writeBytes", "otherBytes")]


class BasicLimits(c.Structure):
    _fields_ = [("times", c.c_longlong * 2), ("flags", w.DWORD),
                ("workingSets", c.c_size_t * 2), ("active", w.DWORD),
                ("affinity", c.c_size_t), ("priority", w.DWORD), ("scheduling", w.DWORD)]


class JobLimits(c.Structure):
    _fields_ = [("basic", BasicLimits), ("io", IoCounters), ("memory", c.c_size_t * 4)]


class Accounting(c.Structure):
    _fields_ = [("times", c.c_longlong * 4), ("faults", w.DWORD), ("total", w.DWORD),
                ("active", w.DWORD), ("terminated", w.DWORD)]


KERNEL.CreateJobObjectW.restype = w.HANDLE
KERNEL.TerminateJobObject.argtypes = [w.HANDLE, w.UINT]
KERNEL.SetInformationJobObject.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD]
KERNEL.QueryInformationJobObject.argtypes = [w.HANDLE, c.c_int, c.c_void_p, w.DWORD, c.c_void_p]
KERNEL.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
KERNEL.IsProcessInJob.argtypes = [w.HANDLE, w.HANDLE, c.POINTER(w.BOOL)]
KERNEL.ResumeThread.argtypes = [w.HANDLE]
KERNEL.OpenProcess.restype = w.HANDLE
KERNEL.GetProcessTimes.argtypes = [w.HANDLE] + [c.POINTER(w.FILETIME)] * 4
KERNEL.GetProcessIoCounters.argtypes = [w.HANDLE, c.POINTER(IoCounters)]
KERNEL.GetProcessHandleCount.argtypes = [w.HANDLE, c.POINTER(w.DWORD)]
KERNEL.GetTickCount.restype = w.DWORD
USER.GetThreadDesktop.restype = w.HANDLE
USER.GetShellWindow.restype = w.HWND
USER.SetThreadDesktop.argtypes = [w.HANDLE]
USER.SetWinEventHook.argtypes = [w.DWORD, w.DWORD, w.HANDLE, EVENT, w.DWORD, w.DWORD, w.DWORD]
USER.SetWinEventHook.restype = w.HANDLE
USER.UnhookWinEvent.argtypes = [w.HANDLE]
USER.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
USER.GetGuiResources.argtypes = [w.HANDLE, w.DWORD]
USER.GetGuiResources.restype = w.DWORD
USER.IsIconic.argtypes = [w.HWND]
USER.SetWindowPos.argtypes = [w.HWND, w.HWND, c.c_int, c.c_int, c.c_int, c.c_int, w.UINT]


def checked(value):
    if not value:
        raise c.WinError(c.get_last_error())
    return value


@contextmanager
def isolated(shell_desktop=False):
    # Receive WinEvents on the target desktop. Never switch the user's input desktop.
    original = checked(USER.GetThreadDesktop(KERNEL.GetCurrentThreadId()))
    if shell_desktop:
        assert USER.GetShellWindow(), "Explorer is required for a real notification area"
        scene, name = original, None
    else:
        name = "CoopStability" + secrets.token_hex(8)
        scene = checked(USER.CreateDesktopW(name, None, None, 0, 0x000F01FF, None))
    try:
        if not shell_desktop:
            checked(USER.SetThreadDesktop(scene))
        job = checked(KERNEL.CreateJobObjectW(None, None))
        try:
            limits = JobLimits()
            limits.basic.flags = 0x2000  # KILL_ON_JOB_CLOSE, no breakaway
            checked(KERNEL.SetInformationJobObject(job, 9, c.byref(limits), c.sizeof(limits)))
            try:
                yield scene, name, job
            except BaseException:
                # Job closure is asynchronous. On a failed assertion wait before
                # TemporaryDirectory tries to remove the pinned desktop/server images.
                if accounting(job)["active"]:
                    checked(KERNEL.TerminateJobObject(job, 99))
                    deadline = time.monotonic() + 10
                    while accounting(job)["active"] and time.monotonic() < deadline:
                        time.sleep(0.05)
                raise
        finally:
            checked(KERNEL.CloseHandle(job))
    finally:
        if not shell_desktop:
            checked(USER.SetThreadDesktop(original))
            checked(USER.CloseDesktop(scene))


def accounting(job):
    info = Accounting()
    checked(KERNEL.QueryInformationJobObject(job, 1, c.byref(info), c.sizeof(info), None))
    return dict(total=info.total, active=info.active, terminated=info.terminated)


@contextmanager
def suspended(name, job, fixture, *extra, output=None):
    home, app, server, dist = fixture
    keys = ("SystemRoot", "windir", "SystemDrive", "COMSPEC", "ProgramFiles",
            "ProgramFiles(x86)", "ProgramW6432", "PATHEXT")
    env = {key: os.environ[key] for key in keys if key in os.environ}
    for key in ("USERPROFILE", "HOME", "COOP_HOME", "COOP_CODE_HOME", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP"):
        env[key] = str(home)
    paths = [str(home), str(Path(env["SystemRoot"]) / "System32")]
    for program in ("git.exe", "node.exe"):
        if resolved := shutil.which(program):
            paths.append(str(Path(resolved).resolve(strict=True).parent))
    env["PATH"] = os.pathsep.join(paths)
    env["COOP_SERVER_HOST_ROOT"] = str(home.parent / "cache")
    env["COOP_EXTERNAL_MCP_PORT"] = "0"
    block = c.create_unicode_buffer("\0".join(
        f"{k}={v}" for k, v in sorted(env.items(), key=lambda kv: kv[0].upper())) + "\0")
    args = [str(app), "--home-dir", str(home), "--server-bin", str(server),
            "--assets-dir", str(dist), "--port", "0", *extra]
    cmd = c.create_unicode_buffer(subprocess.list2cmdline(args))
    info = ProcessInfo()
    startup = StartupInfo(cb=c.sizeof(StartupInfo), desktop=name)
    if output:
        startup.positionSizeFillFlags[7] = 0x100  # STARTF_USESTDHANDLES
        startup.stdio[1] = msvcrt.get_osfhandle(output.fileno())
        os.set_inheritable(output.fileno(), True)
    try:
        checked(KERNEL.CreateProcessW(str(app), cmd, None, None, bool(output), 0x404, block,
                                      str(home), c.byref(startup), c.byref(info)))
    finally:
        if output:
            os.set_inheritable(output.fileno(), False)
    try:
        # Assign before resuming. Accounting includes even short-lived or orphaned descendants.
        checked(KERNEL.AssignProcessToJobObject(job, info.process))
        yield info
    finally:
        if KERNEL.WaitForSingleObject(info.process, 0) == 258:
            KERNEL.TerminateProcess(info.process, 99)
            KERNEL.WaitForSingleObject(info.process, 5000)
        KERNEL.CloseHandle(info.thread)
        KERNEL.CloseHandle(info.process)


def resume(info):
    assert KERNEL.ResumeThread(info.thread) == 1


def clean_exit(info, timeout_ms):
    assert KERNEL.WaitForSingleObject(info.process, timeout_ms) == 0, f"PID {info.pid} exit timeout"
    code = w.DWORD()
    checked(KERNEL.GetExitCodeProcess(info.process, c.byref(code)))
    assert code.value == 0, (info.pid, code.value)


def window_class(hwnd):
    name = c.create_unicode_buffer(100)
    USER.GetClassNameW(w.HWND(hwnd), name, len(name))
    return name.value


def windows(scene, info):
    found = {}

    @ENUMPROC
    def collect(handle, _):
        owner = w.DWORD()
        hwnd = w.HWND(handle)
        USER.GetWindowThreadProcessId(hwnd, c.byref(owner))
        if owner.value == info.pid and (kind := window_class(handle)) in (MAIN, TRAY, SPLASH):
            found.setdefault(kind, []).append((handle, bool(USER.IsWindowVisible(hwnd))))
        return True

    # The private desktop can be empty before the first HWND has been created.
    c.set_last_error(0)
    if not USER.EnumDesktopWindows(scene, collect, 0) and c.get_last_error():
        raise c.WinError(c.get_last_error())
    assert KERNEL.WaitForSingleObject(info.process, 0) == 258, "desktop unexpectedly exited"
    assert all(len(entries) == 1 for entries in found.values()), found
    return {kind: entries[0] for kind, entries in found.items()}


def post(scene, info, kind, message, param=0, data=0):
    hwnd, visible = windows(scene, info)[kind]
    assert visible or kind == TRAY
    checked(USER.PostMessageW(hwnd, message, param, data))


def resize_main(scene, info, width, height):
    hwnd, visible = windows(scene, info)[MAIN]
    assert visible and not USER.IsIconic(hwnd)
    # SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE. Never target the foreground window.
    checked(USER.SetWindowPos(hwnd, None, 0, 0, width, height, 0x16))


def minimized(scene, info):
    return bool(USER.IsIconic(windows(scene, info)[MAIN][0]))


@contextmanager
def visibility(info, events):
    classes = {}

    @EVENT
    def observed(_, event, hwnd, obj, child, thread, tick):
        if obj or child or thread != info.tid or not hwnd:
            return
        kind = window_class(hwnd) or classes.get(hwnd, "")
        if kind:
            classes[hwnd] = kind
        if kind in (MAIN, SPLASH, "") and event in (SHOW, HIDE):
            events.append(dict(window=kind or "unknown", visible=event == SHOW,
                               ms=(tick - start) & 0xFFFFFFFF))

    def pump():
        msg = w.MSG()
        while USER.PeekMessageW(c.byref(msg), None, 0, 0, 1):
            USER.TranslateMessage(c.byref(msg))
            USER.DispatchMessageW(c.byref(msg))

    # Include CREATE so we can name a HIDE that arrives after window destruction.
    # A suspended thread has no GUI queue yet. Scope by PID here and by TID in observed().
    hook = checked(USER.SetWinEventHook(0x8000, HIDE, None, observed, info.pid, 0, 0))
    try:
        start = KERNEL.GetTickCount()
        resume(info)
        yield pump
        pump()
    finally:
        checked(USER.UnhookWinEvent(hook))


def counters(handle):
    times = [w.FILETIME() for _ in range(4)]
    checked(KERNEL.GetProcessTimes(handle, *(c.byref(t) for t in times)))
    io, handles = IoCounters(), w.DWORD()
    checked(KERNEL.GetProcessIoCounters(handle, c.byref(io)))
    checked(KERNEL.GetProcessHandleCount(handle, c.byref(handles)))
    _, _, kernel, user = [(t.dwHighDateTime << 32) | t.dwLowDateTime for t in times]
    return dict(kernel100ns=kernel, user100ns=user, handles=handles.value,
                gdi=USER.GetGuiResources(handle, 0), user=USER.GetGuiResources(handle, 1),
                **{name: getattr(io, name) for name, _ in io._fields_})


def isolated_profile(args, profile):
    expected = profile.resolve(strict=True)
    return any(Path(arg.split("=", 1)[1]).resolve().is_relative_to(expected)
               for arg in args if arg.startswith("--user-data-dir="))


def crash_browser(process, parent, home, job):
    # Hold the verified process object through termination. Never target a PID by name.
    handle = checked(KERNEL.OpenProcess(0x00101001, False, process.pid))
    try:
        member = w.BOOL()
        checked(KERNEL.IsProcessInJob(handle, job, c.byref(member)))
        assert member.value and process.parent() == parent and process.name().lower() == "msedgewebview2.exe"
        args = process.cmdline()
        assert not any(arg.startswith("--type=") for arg in args)
        assert isolated_profile(args, home / "EBWebView")
        assert process.is_running() and process == psutil.Process(process.pid)
        checked(KERNEL.TerminateProcess(handle, 99))
        assert KERNEL.WaitForSingleObject(handle, 5000) == 0
    finally:
        KERNEL.CloseHandle(handle)


def crash_renderer(process, browser, home, job):
    handle = checked(KERNEL.OpenProcess(0x00101001, False, process.pid))
    try:
        member = w.BOOL()
        checked(KERNEL.IsProcessInJob(handle, job, c.byref(member)))
        assert member.value and browser in process.parents()
        assert process.name().lower() == "msedgewebview2.exe"
        args = process.cmdline()
        assert "--type=renderer" in args and isolated_profile(args, home / "EBWebView")
        assert process.is_running() and process == psutil.Process(process.pid)
        checked(KERNEL.TerminateProcess(handle, 99))
        assert KERNEL.WaitForSingleObject(handle, 5000) == 0
    finally:
        KERNEL.CloseHandle(handle)
