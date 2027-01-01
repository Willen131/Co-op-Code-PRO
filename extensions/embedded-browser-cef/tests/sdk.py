"""Exercise real CEF on the inherited NUL-framed pipe, including cross-process handles."""
import ctypes
import json
import os
import subprocess
import sys
import time

if os.name == "nt":
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.MapViewOfFile.restype = ctypes.c_void_p
    kernel.MapViewOfFile.argtypes = [ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32,
                                     ctypes.c_uint32, ctypes.c_size_t]
    kernel.UnmapViewOfFile.argtypes = [ctypes.c_void_p]
    kernel.CloseHandle.argtypes = [ctypes.c_void_p]


def inspect_frame(frame):
    assert not frame["synthetic"]
    if os.name != "nt":
        return
    assert frame["duplicated"]
    field = "shmHandle" if frame["kind"] == "software" else "sharedHandle"
    handle = int(frame[field], 0)
    try:
        if field == "sharedHandle":
            return
        assert frame["pixelFormat"] == "BGRA8"
        assert frame["stride"] == frame["pixelWidth"] * 4
        size = frame["stride"] * frame["pixelHeight"]
        assert size == frame["byteLength"]
        ptr = kernel.MapViewOfFile(handle, 4, 0, 0, size)
        assert ptr, ctypes.get_last_error()
        try:
            frame["pixel"] = ctypes.string_at(ptr, 4)
        finally:
            assert kernel.UnmapViewOfFile(ptr)
    finally:
        assert kernel.CloseHandle(handle)


def run(flags):
    command = [sys.argv[1], "--remote-debugging-pipe", "--host-pid", str(os.getpid()), *flags]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            frames = []
            events = []
            session = None

            def read():
                raw = bytearray()
                while True:
                    ch = child.stdout.read(1)
                    assert ch, ("early EOF", child.poll())
                    if ch == b"\0":
                        break
                    raw.extend(ch)
                msg = json.loads(raw)
                if msg.get("method") == "Coop.osrSurfaceFrame":
                    inspect_frame(msg["params"])
                    frames.append(msg["params"])
                elif "method" in msg:
                    events.append(msg)
                return msg

            def call(method, **params):
                request = dict(id=9007199254740990, method=method, params=params)
                if session:
                    request["sessionId"] = session
                child.stdin.write(json.dumps(request).encode() + b"\0")
                child.stdin.flush()
                while True:
                    msg = read()
                    if "id" in msg:
                        assert msg["id"] == request["id"] and msg.get("sessionId") == session, msg
                        return msg

            target = call("Target.createTarget", url="about:blank")["result"]["targetId"]
            session = call("Target.attachToTarget", targetId=target, flatten=True)["result"]["sessionId"]
            version = call("Browser.getVersion")["result"]
            assert version["cefMode"] == "cef-osr-sdk" and version["jsVersion"] != "protocol-only"
            assert "result" in call("Runtime.enable")
            assert "result" in call("Coop.resize", pixelWidth=500, pixelHeight=250,
                                    scaleFactor=1.25, frameGeneration=7)
            assert "error" in call("Coop.resize", width=320, height=240, frameGeneration=6)
            assert not any(f["frameGeneration"] == 7 for f in frames)
            assert "result" in call("Coop.setVisibility", visible=True)
            assert "result" in call("Coop.setAudioMuted", muted=True)
            assert "result" in call("Coop.setAudioMuted", muted=False)
            assert "error" in call("Coop.setAudioMuted", muted="invalid")
            while not any(f["frameGeneration"] == 7 for f in frames):
                read()
            last = frames[-1]
            assert (last["pixelWidth"], last["pixelHeight"], last["scaleFactor"]) == (500, 250, 1.25)
            print("OSR", last["kind"], last["pixelWidth"], last["pixelHeight"], last["frameGeneration"],
                  last["luidLow"], last["luidHigh"], flush=True)
            if os.name == "nt" and flags:
                assert last["kind"] == "software"
            assert "result" in call("Emulation.setDefaultBackgroundColorOverride",
                                    color={"r": 24, "g": 24, "b": 27, "a": 1})
            assert "result" in call("Emulation.setEmulatedMedia",
                                    features=[{"name": "prefers-color-scheme", "value": "dark"}])
            def measure_resume(label, expected_kind):
                assert "result" in call("Coop.setVisibility", visible=False)
                before = len(frames)
                assert "result" in call("Coop.requestFrame")
                assert len(frames) == before
                resume = time.perf_counter()
                assert "result" in call("Coop.setVisibility", visible=True, frameRate=60)
                while len(frames) == before:
                    read()
                if os.name == "nt":
                    assert frames[before]["kind"] == expected_kind, frames[before]
                print(label, "Resume to first OSR frame (ms)", round((time.perf_counter()-resume)*1000, 3), flush=True)

            def check_zoom(factor):
                expr = """new Promise(resolve => requestAnimationFrame(() =>
                          requestAnimationFrame(() => resolve([innerWidth, devicePixelRatio,
                          document.documentElement.style.zoom]))))"""
                reply = call("Runtime.evaluate", expression=expr, awaitPromise=True, returnByValue=True)
                width, dpr, css = reply["result"]["result"]["value"]
                assert abs(width - 400 / factor) <= 1 and abs(dpr - 1.25 * factor) < 0.01, reply
                assert not css, reply

            measure_resume("warm", last["kind"])
            for invalid in [0, 5.1, "1.25"]:
                assert "error" in call("Coop.setZoomFactor", zoomFactor=invalid)
            assert "result" in call("Coop.setZoomFactor", zoomFactor=1.5)
            check_zoom(1.5)
            assert "result" in call("Coop.setRenderMode", mode="hardware")
            assert "result" in call("Coop.setRenderMode", mode="software")
            measure_resume("after render mode switch", "software")
            check_zoom(1.5)
            assert "result" in call("Page.enable")
            before = len(events)
            assert "result" in call("Page.navigate", url="data:text/html,<body>zoom</body>")
            while "Page.loadEventFired" not in (e["method"] for e in events[before:]):
                read()
            check_zoom(1.5)
            assert "result" in call("Coop.setZoomFactor", zoomFactor=1)
            check_zoom(1)
            assert call("Page.captureScreenshot", format="png")["result"]["data"].startswith("iVBORw0KGgo")
            assert "error" in call("Coop.setVisibility", visible="invalid")
            for generation, (width, scale) in enumerate([(1002, 1.25), (799, 1.5), (801, 1.75)], 8):
                assert "result" in call("Coop.resize", pixelWidth=width, pixelHeight=251,
                                        scaleFactor=scale, frameGeneration=generation)
                while not any(f["frameGeneration"] == generation for f in frames):
                    read()
                assert frames[-1]["layoutRevision"] == generation
                assert (frames[-1]["pixelWidth"], frames[-1]["pixelHeight"]) == (width, 251)
            expr = """document.body.innerHTML='<input>'; document.querySelector('input').focus();
                      document.documentElement.style.background='rgb(17,34,51)';
                      [1,2,3].map(x => x*x).join(',')"""
            result = call("Runtime.evaluate", expression=expr, returnByValue=True)
            assert result["result"]["result"]["value"] == "1,4,9", result
            assert any(m["method"] == "Runtime.executionContextCreated" for m in events)
            if os.name == "nt":
                while not any(f.get("pixel") == bytes([51, 34, 17, 255]) for f in frames):
                    read()
            replacement = {"from": 4294967295, "to": 4294967295}
            composition = call("Coop.imeSetComposition", text="中文", cursorPos=1,
                               selectionRange={"from": 1, "to": 1}, replacementRange=replacement)
            assert "result" in composition, composition
            if os.name == "nt":
                while not any(e["method"] == "Coop.imeCompositionRangeChanged" and
                              len(e["params"]["characterBounds"]) == 2 for e in events):
                    read()
                change = next(e["params"] for e in events if
                              e["method"] == "Coop.imeCompositionRangeChanged" and
                              len(e["params"]["characterBounds"]) == 2)
                assert change["caretRect"]["x"] == change["characterBounds"][1]["x"]
                assert change["caretRect"]["height"] > 0
                print("IME", change["caretRect"], flush=True)
            assert "result" in call("Coop.imeCommitText", text="中文", replacementRange=replacement)
            value = call("Runtime.evaluate", expression="document.querySelector('input').value")
            assert value["result"]["result"]["value"] == "中文", value
            assert "result" in call("Coop.imeFinishComposingText", keepSelection=False)
            assert "result" in call("Coop.imeCancelComposition")
            assert "result" in call("Target.closeTarget", targetId=target)
            child.stdin.close()
            assert child.wait() == 0
        finally:
            if child.poll() is None:
                child.kill()


run(["--software-fallback", "--adapter-luid", "4294967295:-2"])
if os.name == "nt":
    run(["--adapter-luid", "4294967295:-2"])
    run([])
