"""Exercise real Windows shell I/O, OSC 7501 subscriptions and Ctrl+C through coop-server.

python -B scripts/approval-journey/pty_shells.py target/release/coop-server.exe
"""
import argparse
from contextlib import contextmanager
import ctypes as c
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import shutil
import tempfile
import time

import psutil
from websockets.sync.client import connect

from run import ROOT, request, seed
from transport import local_server


# The foreground program stays alive until interrupted, even after reporting "done".
# Every transition is acknowledged by the test before the next command is written.
WORKER = r"""
const fs = require("node:fs");
const readline = require("node:readline");
if (!process.stdin.isTTY || !process.stdout.isTTY) throw Error("No terminal");
if (process.argv[2] === "after") {
  console.log("PTY_STILL_INTERACTIVE");
  // Read actual ConPTY input bytes in raw mode, one outstanding probe at a time.
  const reply = Buffer.from("\x1b]7501;?\x1b\\");
  const ends = [["BEL", "\x07"], ["ST", "\x1b\\"]];
  let current = 0;
  let input = Buffer.alloc(0);
  process.stdin.setRawMode(true);
  function query() {
    process.stdout.write("\x1b]7501;?" + ends[current][1]);
  }
  process.stdin.on("data", chunk => {
    input = Buffer.concat([input, chunk]);
    if (!input.equals(reply.subarray(0, input.length))) {
      throw Error("Unexpected probe reply: " + input.toString("hex"));
    }
    if (input.length < reply.length) return;
    console.log("PTY_PROBE_" + ends[current][0] + "_" + input.toString("hex"));
    if (++current === ends.length) {
      process.stdin.setRawMode(false);
      process.stdin.pause();
    } else {
      input = Buffer.alloc(0);
      query();
    }
  });
  query();
} else {
  fs.writeFileSync("worker.pid", String(process.pid));
  const input = readline.createInterface({ input: process.stdin, terminal: false });
  const report = (state) => {
    process.stdout.write("\x1b]7501;id=shell:state=" + state + "\x07");
    console.log("PTY_REPORT_" + state);
  };
  input.on("line", report);
  report("working");
}
"""
LIFECYCLE = [
    ("working", "running"),
    ("blocked:kind=permission", "approval"),
    ("blocked:kind=auth", "authentication"),
    ("blocked:kind=question", "input"),
    ("error", "failed"),
    ("done", "completed"),
]
SET_PROMPT = {
    "powershell": "function prompt { $env:TEST_PS }; ",
    "cmd": "prompt %TEST_PS%$G & ",
    "bash": "PS1=$TEST_PS; ",
}


def socket(url, token):
    return connect(url, additional_headers={"Authorization": f"Bearer {token}"},
                   proxy=None, open_timeout=5, close_timeout=3)


@contextmanager
def subscription(url, token, method, **payload):
    with socket(url, token) as ws:
        ws.send(json.dumps(dict(_tag="Request", id="1", tag=method, payload=payload, headers=[])))

        def read(deadline):
            frame = json.loads(ws.recv(timeout=max(0, deadline - time.monotonic())))
            assert frame["_tag"] == "Chunk" and frame["requestId"] == "1", frame
            item, = frame["values"]
            ws.send(json.dumps(dict(_tag="Ack", requestId="1")))
            return item

        yield read


def expect_status(read, ids, pid, status):
    deadline = time.monotonic() + 10
    seen = []
    try:
        while True:
            item = read(deadline)
            if item["type"] == "remove":
                assert status == "remove" and all(item[key] == val for key, val in ids.items()), item
                return
            assert item["type"] == "upsert", item
            row = item["terminal"]
            assert row["pid"] == pid and all(row[key] == val for key, val in ids.items()), row
            seen.append(row.get("activity"))
            if row.get("activity") == status:
                assert row["status"] == "running", row
                return
    except TimeoutError as exc:
        raise AssertionError(f"{ids}: expected {status}, got {seen}") from exc


def interrupt(worker, write):
    # Pin before sending Ctrl+C. Looking up a PID after a quick exit loses its exit code.
    kernel = c.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    handle = w.HANDLE(kernel.OpenProcess(0x100000 | 0x1000, False, worker.pid))
    if not handle:
        raise c.WinError(c.get_last_error())
    try:
        assert worker.is_running()
        write("\x03")
        assert kernel.WaitForSingleObject(handle, 10000) == 0, "Worker ignored Ctrl+C"
        code = w.DWORD()
        if not kernel.GetExitCodeProcess(handle, c.byref(code)):
            raise c.WinError(c.get_last_error())
        assert code.value == 0xC000013A, hex(code.value)
    finally:
        kernel.CloseHandle(handle)


class Output:
    def __init__(self, read, pid):
        self.read = read
        initial = read(time.monotonic() + 10)
        assert initial["type"] == "snapshot" and initial["snapshot"]["pid"] == pid, initial
        self.text = initial["snapshot"]["history"]
        self.sequence = initial["snapshot"]["sequence"]

    def expect(self, marker):
        deadline = time.monotonic() + 15
        try:
            while marker not in self.text:
                event = self.read(deadline)
                assert event["type"] in ("output", "activity"), event
                assert event["sequence"] > self.sequence
                self.sequence = event["sequence"]
                self.text += event.get("data", "")
        except TimeoutError as exc:
            raise AssertionError(f"Missing {marker!r}, output tail {self.text[-500:]!r}") from exc


def exercise_shell(url, token, workspace, shell, node):
    print(f"Starting {shell}", flush=True)
    ids = dict(threadId="thr_journey", terminalId=shell.stem)
    path = os.pathsep.join(map(str, [node.parent, Path(os.environ["SystemRoot"]) / "System32"]))
    env = dict(PATH=path, PATHEXT=".COM;.EXE;.BAT;.CMD", CHERE_INVOKING="1",
               MSYS2_PATH_TYPE="inherit", TEST_PS="PTY_NEXT_PROMPT")
    with socket(url, token) as rpc, subscription(url, token, "subscribeTerminalMetadata") as metadata:
        initial = metadata(time.monotonic() + 10)
        assert initial["type"] == "snapshot" and initial["terminals"] == [], initial
        snapshot = request(rpc, "terminal.open", **ids, cwd=str(workspace), shell=str(shell), env=env)
        try:
            assert snapshot["status"] == "running" and snapshot["pid"], snapshot
            process = psutil.Process(snapshot["pid"])
            assert shell.samefile(process.exe()), (shell, process.exe())
            expect_status(metadata, ids, process.pid, None)

            def write(data):
                assert process.is_running()
                request(rpc, "terminal.write", **ids, expectedPid=process.pid, data=data)

            with subscription(url, token, "terminal.observe", **ids) as events:
                output = Output(events, process.pid)
                write(SET_PROMPT[shell.stem.lower()] + "node.exe pty.cjs\r")
                for wire, status in LIFECYCLE:
                    if wire != "working":
                        write(wire + "\r")
                    output.expect("PTY_REPORT_" + wire)
                    assert "\x1b]7501;id=shell:state=" + wire in output.text, output.text[-500:]
                    expect_status(metadata, ids, process.pid, status)

                worker = psutil.Process(int((workspace / "worker.pid").read_text()))
                assert worker.create_time() >= process.create_time() and node.samefile(worker.exe())
                assert process in worker.parents()
                request(rpc, "terminal.resize", **ids, cols=104, rows=32)
                started = time.monotonic()
                interrupt(worker, write)
                # PowerShell flushes typeahead while handling Ctrl+C. Wait for a new
                # prompt that can't be mistaken for the echoed command or a repaint.
                output.expect(env["TEST_PS"])
                write("node.exe pty.cjs after\r")
                output.expect("PTY_STILL_INTERACTIVE")
                elapsed = round((time.monotonic() - started) * 1000)
                reply = b"\x1b]7501;?\x1b\\".hex()
                for end in ("BEL", "ST"):
                    output.expect(f"PTY_PROBE_{end}_{reply}")
                assert "\x1b[1;1R" not in output.text
                with subscription(url, token, "terminal.observe", **ids) as replay:
                    restored = replay(time.monotonic() + 10)["snapshot"]
                    assert restored["pid"] == process.pid and restored["status"] == "running"
                    assert (restored["cols"], restored["rows"]) == (104, 32)
                    assert "PTY_STILL_INTERACTIVE" in restored["history"]
                    assert "\x1b]7501;?" not in restored["history"]
                    for end in ("BEL", "ST"):
                        assert f"PTY_PROBE_{end}_{reply}" in restored["history"]
                    for wire, _ in LIFECYCLE:
                        assert "\x1b]7501;id=shell:state=" + wire in restored["history"], wire
        finally:
            request(rpc, "terminal.close", **ids)
        expect_status(metadata, ids, process.pid, "remove")
        process.wait(timeout=10)
        assert not process.is_running() and not worker.is_running()
        print(f"{shell.name} passed {len(LIFECYCLE)} OSC states, BEL/ST queries -> {reply}, Ctrl+C and next command "
              f"{elapsed} ms, resize, replay and close", flush=True)


def exercise(server, home):
    system = Path(os.environ["SystemRoot"]) / "System32"
    git = Path(shutil.which("git.exe")).resolve(strict=True)
    bash = git.parents[1] / "usr/bin/bash.exe"
    assert (bash.parent / "msys-2.0.dll").is_file(), bash
    node = Path(shutil.which("node.exe")).resolve(strict=True)
    workspace = home / "workspace"
    workspace.mkdir()
    (workspace / "pty.cjs").write_text(WORKER, encoding="utf8")
    with local_server(server, home) as (addr, token):
        url = f"ws://{addr}/ws?orchestrationProtocol=2"
        seed(url, token, workspace, "pty-shells")
        for shell in [system / "cmd.exe", system / "WindowsPowerShell/v1.0/powershell.exe", bash]:
            exercise_shell(url, token, workspace, shell.resolve(strict=True), node)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--home-dir", type=Path, default=ROOT / ".tmp")
    args = parser.parse_args()
    if not __debug__ or os.name != "nt":
        parser.error("Requires Windows and assertions")
    if not args.home_dir.resolve().is_relative_to(ROOT):
        parser.error("Use an isolated workspace directory")
    args.home_dir.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(prefix="pty-", dir=args.home_dir) as folder:
        exercise(args.server.resolve(strict=True), Path(folder))
