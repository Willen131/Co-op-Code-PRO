"""Real WebView2 on a private Win32 desktop, Python + psutil + Node required.

python -B scripts/approval-journey/desktop.py target/release/coop-desktop.exe target/release/coop-server.exe apps/web/dist
"""
import argparse
import ctypes as c
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import secrets
import shutil
import sqlite3
import subprocess
import tempfile
import time

import psutil

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / "target/approval-verification/desktop"
if os.name == "nt":
    KERNEL = c.WinDLL("kernel32", use_last_error=True)
    USER = c.WinDLL("user32", use_last_error=True)
    USER.CreateDesktopW.restype = w.HANDLE
    USER.CloseDesktop.argtypes = [w.HANDLE]
    USER.ShowWindowAsync.argtypes = [w.HWND, c.c_int]
    KERNEL.CloseHandle.argtypes = [w.HANDLE]
    KERNEL.OpenProcess.restype = w.HANDLE
    KERNEL.QueryFullProcessImageNameW.argtypes = [w.HANDLE, w.DWORD, w.LPWSTR, c.POINTER(w.DWORD)]
    KERNEL.WaitForSingleObject.argtypes = [w.HANDLE, w.DWORD]
    KERNEL.GetExitCodeProcess.argtypes = [w.HANDLE, c.POINTER(w.DWORD)]
    KERNEL.TerminateProcess.argtypes = [w.HANDLE, w.UINT]
    ENUMPROC = c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    USER.EnumDesktopWindows.argtypes = [w.HANDLE, ENUMPROC, w.LPARAM]
else:
    KERNEL = USER = ENUMPROC = None


class StartupInfo(c.Structure):
    _fields_ = [
        ("cb", w.DWORD), ("reserved", w.LPWSTR), ("desktop", w.LPWSTR), ("title", w.LPWSTR),
        ("positionSizeFillFlags", w.DWORD * 8), ("show", w.WORD), ("reservedSize", w.WORD),
        ("reservedBytes", c.c_void_p), ("stdio", w.HANDLE * 3),
    ]


class ProcessInfo(c.Structure):
    _fields_ = [("process", w.HANDLE), ("thread", w.HANDLE), ("pid", w.DWORD), ("tid", w.DWORD)]


def window_info(desktop, pid):
    windows = []

    @ENUMPROC
    def collect(handle, _):
        owner = w.DWORD()
        hwnd = w.HWND(handle)
        USER.GetWindowThreadProcessId(hwnd, c.byref(owner))
        if owner.value == pid:
            name = c.create_unicode_buffer(256)
            USER.GetClassNameW(hwnd, name, len(name))
            if name.value == "CoopCodeNativeHostWindow":
                rect = w.RECT()
                USER.GetWindowRect(hwnd, c.byref(rect))
                windows.append(dict(hwnd=handle, className=name.value,
                                    visible=bool(USER.IsWindowVisible(hwnd)),
                                    minimized=bool(USER.IsIconic(hwnd)),
                                    size=[rect.right - rect.left, rect.bottom - rect.top]))
        return True

    c.set_last_error(0)
    if not USER.EnumDesktopWindows(desktop, collect, 0) and c.get_last_error():
        raise c.WinError(c.get_last_error())
    return windows


# This external driver runs only in a disposable copy of index.html. It exercises
# public IPC, RPC and the shipped DOM. No React state or response interception.
DRIVER = r"""
(async () => {
  const bridge = window.desktopBridge;
  const key="desktop-verification";
  const report = JSON.parse(localStorage.getItem(key) || "null") ||
    {steps: [], platform:bridge.getClientPlatform()};
  const completed=step=>report.steps.includes(step);
  if(completed("steered"))return;
  async function mark(step) {
    if(!completed(step))report.steps.push(step);
    localStorage.setItem(key,JSON.stringify(report));
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({...settings,desktopJourney:report});
  }
  function find(test) {
    return new Promise(resolve => {
      const observer = new MutationObserver(check);
      observer.observe(document.body,{subtree:true,childList:true,characterData:true,attributes:true});
      function check() {
        const element = test();
        if (element) {observer.disconnect();resolve(element);}
      }
      check();
    });
  }
  const buttons = () => [...document.querySelectorAll('button')].filter(b => !b.disabled && b.getClientRects().length);
  const button = label => find(() => buttons().find(b => b.textContent.includes(label)));
  try {
    await mark("bridge");
    const [origin] = await bridge.readLocalEnvironmentBootstraps();
    if (origin.httpBaseUrl !== location.origin || location.hostname !== "127.0.0.1") throw Error("unexpected origin");
    const bearer = await bridge.getLocalEnvironmentBearerToken();
    const response = await fetch("/api/auth/websocket-ticket/rpc", {
      method:"POST",headers:{Authorization:"Bearer "+bearer},
    });
    if (!response.ok) throw Error("ticket "+response.status);
    const {ticket} = await response.json();
    const url = new URL("/ws", origin.wsBaseUrl);
    url.searchParams.set("wsTicket",ticket);
    url.searchParams.set("orchestrationProtocol","2");
    const socket = new WebSocket(url);
    await new Promise((resolve,reject) => {socket.onopen=resolve;socket.onerror=()=>reject(Error("socket"));});
    async function rpc(payload, tag="orchestration.dispatchCommand") {
      const id = crypto.randomUUID();
      return new Promise((resolve,reject) => {
        socket.onmessage = ({data}) => {
          const message = JSON.parse(data);
          if(message.requestId!==id) return;
          if(message.exit?._tag==="Success")resolve();
          else reject(Error("RPC "+payload.type));
        };
        socket.send(JSON.stringify({_tag:"Request",id,tag,payload:{...payload,commandId:id},headers:[]}));
      });
    }
    await mark("rpc");
    const projectId="project-desktop", threadId="thread-desktop";
    const modelSelection={instanceId:"codex",model:"gpt-6-astra"};
    if(!completed("project")){
      await rpc({type:"project.create",projectId,title:"Desktop fixture",workspaceRoot:WORKSPACE},"projects.mutate");
      await mark("project");
    }
    if(!completed("created"))await rpc({type:"thread.create",projectId,threadId,title:"Desktop journey",providerInstanceId:"codex",
               runtimeMode:"approval-required",interactionMode:"default",modelSelection});
    const send = (text, deliveryIntent) => rpc({type:"message.dispatch",threadId,messageId:crypto.randomUUID(),
      createdBy:"user",creationSource:"web",text,attachments:[],modelSelection,
      dispatchMode:{type:"start_immediately"},deliveryIntent});
    await mark("created");
    (await button("Desktop journey")).click();
    await find(()=>document.querySelector("main h2")?.textContent.includes("Desktop journey"));
    if(!completed("dispatched"))await send("BEGIN","auto");
    await mark("dispatched");
    if(!completed("dismissed")){
      const next=await find(()=>buttons().find(b=>/Cobalt|Standard/.test(b.textContent)) ||
        document.body.innerText.includes("Provider continued."));
      if(next!==true){
        if(next.textContent.includes("Cobalt"))next.click();
        await button("Standard");
        const progress = await find(()=>[...document.querySelectorAll("[data-task-plan-header-trigger]")]
          .find(node=>/1\s*\/\s*3/.test(node.textContent)));
        report.planVisible = progress.getClientRects().length > 0;
        await mark("question-2");
        (await find(()=>document.querySelector("[data-pending-user-input-dismiss]"))).click();
      }
    }
    await find(()=>document.body.innerText.includes("Provider continued."));
    await mark("dismissed");
    await send("STEER","steer");
    await find(()=>document.body.innerText.includes("Steer received."));
    if(document.querySelector("[data-pending-user-input-toggle]"))throw Error("pending question remains");
    socket.close();
    await mark("steered");
  } catch(error) {
    report.error=String(error.message).slice(0,140);
    await mark("failed");
  }
})();
"""


def prepare(folder, arguments):
    home = folder / "home"
    workspace = home / "project"
    workspace.mkdir(parents=True)
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith("GIT_")}
    env.update(HOME=str(home), USERPROFILE=str(home), GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL=os.devnull)
    subprocess.run(["git", "init", "--quiet", "--template=", str(workspace)],
                   env=env, check=True, timeout=10, creationflags=subprocess.CREATE_NO_WINDOW)
    userdata = home / "userdata"
    userdata.mkdir()
    node = shutil.which("node")
    if not node:
        raise RuntimeError("node executable not found on PATH")
    wrapper = home / "codex.cmd"
    wrapper.write_text(f'@echo off\r\n"{node}" "{HERE / "codex.mjs"}" "%~dp0." %*\r\n',
                       encoding="utf8", newline="")
    (home / "scenario").write_text("E", encoding="ascii")
    settings = dict(providerInstances=dict(codex=dict(driver="codex", enabled=True,
                    config=dict(binaryPath=str(wrapper), setupMode="external"))))
    (userdata / "settings.json").write_text(json.dumps(settings), encoding="utf8")
    executable = Path(shutil.copyfile(arguments.desktop, folder / "coop-desktop.exe"))
    server = Path(shutil.copyfile(arguments.server, folder / "coop-server.exe"))
    dist = shutil.copytree(arguments.dist, folder / "dist")
    index = dist / "index.html"
    html = index.read_text("utf8")
    assert "</body>" in html
    index.write_text(html.replace("</body>", '<script src="/journey.js"></script></body>'), "utf8")
    (dist / "journey.js").write_text(DRIVER.replace("WORKSPACE", json.dumps(str(workspace))), "utf8")
    return home, executable, server, dist


def launch(desktop_name, home, executable, server, dist, duration, *, external_port=0, git_dir=None):
    environment = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC",
                   "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432") if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_HOME", "COOP_CODE_HOME", "PATH"):
        environment[key] = str(home)
    # The private fixture owns both home and the sibling Git project. MCP permits
    # projects under AppData only when they are descendants of the process temp root.
    environment["TEMP"] = environment["TMP"] = str(home.parent)
    if git_dir is not None:
        environment["PATH"] = os.pathsep.join([str(home), str(git_dir)])
    environment["COOP_EXTERNAL_MCP_PORT"] = str(external_port)
    environment["COOP_SERVER_HOST_ROOT"] = str(home.parent / "cache")
    block = c.create_unicode_buffer("\0".join(
        f"{k}={v}" for k, v in sorted(environment.items(), key=lambda kv: kv[0].upper())) + "\0")
    args = [str(executable), "--home-dir", str(home), "--server-bin", str(server),
            "--assets-dir", str(dist), "--port", "0", "--exit-after-ms", str(duration)]
    cmd = c.create_unicode_buffer(subprocess.list2cmdline(args))
    info = ProcessInfo()
    startup = StartupInfo(cb=c.sizeof(StartupInfo), desktop=desktop_name)
    create_unicode_environment = 0x400
    if not KERNEL.CreateProcessW(str(executable),cmd,None,None,False,create_unicode_environment,
                                 block,str(home),c.byref(startup),c.byref(info)):
        raise c.WinError(c.get_last_error())
    KERNEL.CloseHandle(info.thread)
    return info


def bridge_loaded(home):
    try:
        doc = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
    except (FileNotFoundError, PermissionError, json.JSONDecodeError):
        return False
    return "bridge" in doc.get("settings", doc).get("desktopJourney", {}).get("steps", [])


def sogou_images():
    import winreg

    for view in (winreg.KEY_WOW64_32KEY, winreg.KEY_WOW64_64KEY):
        try:
            with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\SogouInput", 0,
                                winreg.KEY_QUERY_VALUE | view) as key:
                folder, _ = winreg.QueryValueEx(key, "")
                version, _ = winreg.QueryValueEx(key, "Version")
        except OSError:
            continue
        if (isinstance(folder, str) and Path(folder).is_absolute() and isinstance(version, str)
                and all(part.isdecimal() for part in version.split("."))):
            yield Path(folder) / version / "SGTool.exe"


def verified_host_ime(image, installed, sandbox_roots):
    if image.name.lower() != "sgtool.exe" or image not in installed:
        return False
    if any(image.is_relative_to(root) for root in sandbox_roots):
        return False
    try:
        return image.resolve(strict=True) == image
    except OSError:
        return False


def process_image(process):
    # psutil.exe() can fall back to argv[0]. Only trust a kernel-reported image.
    handle = KERNEL.OpenProcess(0x1000, False, process.pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not handle:
        return None
    try:
        image = c.create_unicode_buffer(32768)
        size = w.DWORD(len(image))
        if KERNEL.QueryFullProcessImageNameW(handle, 0, image, c.byref(size)) and process.is_running():
            return Path(image.value)
    finally:
        KERNEL.CloseHandle(handle)
    return None


def business_children(processes, roots, diagnostics):
    # TSF can start the host's IME in our process tree. Never exempt by name alone.
    tracked, protected = [], set()
    for process in processes:
        try:
            if not process.is_running():
                continue
            if process.name().lower() == "sgtool.exe":
                image = process_image(process)
                if image and verified_host_ime(image, sogou_images(), roots):
                    row = dict(pid=process.pid, created=process.create_time(), image=str(image))
                    diagnostics.append(row)
                    print("Verified host IME:", json.dumps(row), flush=True)
                    continue
                # An unknown external helper still fails the test. Only a copy inside
                # the fixture is safe to terminate if machine registration is absent.
                if (not image or not any(image.is_relative_to(root) for root in roots)
                        or image.resolve(strict=True) != image):
                    protected.add(process)
        except psutil.NoSuchProcess:
            continue
        except (psutil.AccessDenied, OSError):
            protected.add(process)
        tracked.append(process)
    return tracked, protected


def observe(scene, info, home, duration):
    parent = psutil.Process(info.pid)
    observed = set()
    summary = {"pid":info.pid,"samples":[]}
    started = time.monotonic()
    # --exit-after-ms starts in the resident loop, after image relocation.
    # Reserve the original total wait budget, even on a slow cold launch.
    deadline = started + (2500 + duration // 2 + 2 * 500 + duration + 15000) / 1000
    try:
        for delay in (2500, duration // 2):
            if KERNEL.WaitForSingleObject(info.process, delay) == 0:
                break
            windows = window_info(scene, info.pid)
            if summary["samples"]:
                while not (any(w["visible"] and not w["minimized"] for w in windows)
                           and bridge_loaded(home)):
                    if time.monotonic() >= deadline - duration / 1000 - 1:
                        raise TimeoutError("desktop window and renderer never became ready")
                    if KERNEL.WaitForSingleObject(info.process, 100) == 0:
                        raise RuntimeError("desktop exited before renderer readiness")
                    windows = window_info(scene, info.pid)
            snapshot = {"windows":windows,"children":[]}
            for process in parent.children(recursive=True):
                observed.add(process)
                try:
                    binary = process.name()
                    args = process.cmdline()
                    child = {"pid":process.pid,"name":binary}
                    assert not any(a.startswith("--remote-debugging-port") for a in args)
                    if binary.lower()=="msedgewebview2.exe":
                        child["renderer"] = "--type=renderer" in args
                        child["isolated"] = any(str(home / "EBWebView").lower() in a.lower() for a in args)
                    if binary.lower()=="coop-server.exe":
                        assert args[args.index("--home-dir")+1] == str(home)
                        child["listeners"] = [list(s.laddr) for s in process.net_connections("tcp")
                                              if s.status=="LISTEN"]
                    snapshot["children"].append(child)
                except psutil.NoSuchProcess:
                    continue
            summary["samples"].append(snapshot)
        # Address only our private desktop's verified process and window class.
        windows = window_info(scene, info.pid)
        if windows and windows[0]["visible"] and not windows[0]["minimized"]:
            hwnd = windows[0]["hwnd"]
            changes = []
            for command in (6, 9):  # SW_MINIMIZE, SW_RESTORE
                current = window_info(scene, info.pid)
                assert current and current[0]["hwnd"] == hwnd
                USER.ShowWindowAsync(hwnd, command)
                KERNEL.WaitForSingleObject(info.process, 500)
                changes.append(window_info(scene, info.pid))
            summary["minimizeRestore"] = changes
        remaining_ms = max(0, min(duration + 15000, int((deadline - time.monotonic()) * 1000)))
        if KERNEL.WaitForSingleObject(info.process, remaining_ms) != 0:
            raise TimeoutError("desktop timed exit failed")
        exit_code = w.DWORD()
        KERNEL.GetExitCodeProcess(info.process, c.byref(exit_code))
        summary.update(exitCode=exit_code.value,elapsedMs=round((time.monotonic()-started)*1000))
    finally:
        if KERNEL.WaitForSingleObject(info.process,0) != 0:
            if parent.is_running():
                observed.update(parent.children(recursive=True))
            KERNEL.TerminateProcess(info.process,1)
            KERNEL.WaitForSingleObject(info.process,5000)
        KERNEL.CloseHandle(info.process)
        summary["hostIme"] = []
        roots = (ROOT, home.parent.resolve(), Path(tempfile.gettempdir()).resolve())
        tracked, protected = business_children(observed, roots, summary["hostIme"])
        if "exitCode" in summary:
            _, tracked = psutil.wait_procs(tracked, timeout=8)
            summary["survivingChildren"] = [p.pid for p in tracked]
        # A host failure must not strand a detached test server in a temporary profile.
        for process in tracked:
            if process in protected:
                continue
            try:
                if process.is_running() and process.create_time() == psutil.Process(process.pid).create_time():
                    process.kill()
            except psutil.NoSuchProcess:
                continue
        _, remaining = psutil.wait_procs(tracked, timeout=10)
        assert not remaining, remaining
    return summary


def verify_data(home, evidence, summary):
    database = (home / "userdata/statev2.sqlite").as_uri()
    db = sqlite3.connect(database + "?mode=ro", uri=True)
    try:
        assert db.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        rows = db.execute(
            "SELECT kind,status FROM orchestration_v2_projection_runtime_requests "
            "WHERE thread_id='thread-desktop'"
        ).fetchall()
        assert rows == [("user_input", "resolved")], rows
        plans = db.execute(
            "SELECT payload_json FROM orchestration_v2_projection_plans "
            "WHERE thread_id='thread-desktop' AND status='active'"
        ).fetchall()
        assert len(plans) == 1, plans
        plan = json.loads(plans[0][0])
        assert [s["status"] for s in plan["steps"]] == ["completed", "pending", "pending"]
        summary.update(requests=rows, plan=plan)
        for table in ("projection_runs", "projection_nodes", "projection_turn_items", "effect_outbox"):
            active = db.execute(
                f"SELECT status FROM orchestration_v2_{table} "
                "WHERE status IN ('queued','pending','starting','running','waiting')"
            ).fetchall()
            assert not active, (table, active)
    finally:
        db.close()
    wire = [json.loads(s) for s in (evidence / "wire.jsonl").read_text("utf8").splitlines()]
    incoming = [row["received"] for row in wire if "received" in row]
    assert [row.get("method") for row in incoming] == ["turn/start", None, None, "turn/steer"]
    assert incoming[1]["id"] == 80 and incoming[1]["result"]["success"]
    assert incoming[2] == {"id":77, "result":{"answers":{}}}
    turn = next(row["sent"]["params"]["turnId"] for row in wire
                if row.get("sent", {}).get("method") == "item/tool/requestUserInput")
    assert incoming[3]["params"]["expectedTurnId"] == turn
    assert incoming[3]["params"]["input"][0]["text"] == "STEER"


def run(arguments):
    if os.name != "nt":
        raise SystemExit("desktop.py requires Windows (Win32 private desktop + WebView2)")
    if not __debug__:
        raise SystemExit("Journey verification requires Python assertions enabled.")
    out_dir = arguments.out_dir.resolve()
    if not out_dir.is_relative_to(ROOT):
        raise ValueError(f"Output dir must live inside repo: {out_dir}")
    out_dir.mkdir(exist_ok=True, parents=True)
    evidence = Path(tempfile.mkdtemp(dir=out_dir))
    print("Evidence:",evidence,flush=True)
    with tempfile.TemporaryDirectory(dir=evidence, prefix="coop-desk-") as tmp:
        home, app, server, dist = prepare(Path(tmp),arguments)
        name = "CoopJourney" + secrets.token_hex(8)
        # Never switch to this desktop or send global keyboard / mouse input.
        scene = USER.CreateDesktopW(name,None,None,0,0x000F01FF,None)
        if not scene:
            raise c.WinError(c.get_last_error())
        try:
            info = launch(name,home,app,server,dist,arguments.duration,
                          git_dir=Path(shutil.which("git")).parent)
            summary = observe(scene, info, home,arguments.duration)
        finally:
            USER.CloseDesktop(scene)
        for filename in ("server.log", "wire.jsonl"):
            if (home/filename).is_file():
                shutil.copyfile(home/filename,evidence/filename)
        settings=home/"userdata/client-settings.json"
        if settings.is_file():
            doc = json.loads(settings.read_text("utf8"))
            summary["bridge"] = doc.get("settings", doc).get("desktopJourney")
        (evidence/"result.json").write_text(json.dumps(summary,indent=2),"utf8")
        print(json.dumps(summary),flush=True)
        assert summary["exitCode"] == 0 and not summary["survivingChildren"]
        assert summary["elapsedMs"] >= arguments.duration
        assert any(w["visible"] and not w["minimized"] for s in summary["samples"] for w in s["windows"])
        children=[p for s in summary["samples"] for p in s["children"]]
        assert any(p.get("renderer") for p in children)
        assert all(p.get("isolated") for p in children if p.get("renderer"))
        assert any(p.get("listeners") for p in children)
        assert all(host=="127.0.0.1" for p in children for host,_ in p.get("listeners",[]))
        assert summary["bridge"]["steps"][-1]=="steered"
        assert summary["bridge"]["platform"] == "win32" and summary["bridge"]["planVisible"]
        assert [change[0]["minimized"] for change in summary["minimizeRestore"]] == [True, False]
        verify_data(home,evidence,summary)
        (evidence/"result.json").write_text(json.dumps(summary,indent=2),"utf8")
        print("Native desktop journey passed.", flush=True)


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    for arg in ("desktop","server","dist"):
        parser.add_argument(arg,type=Path)
    parser.add_argument("--duration",type=int,default=12000)
    parser.add_argument("--out-dir",type=Path,default=OUT)
    run(parser.parse_args())
