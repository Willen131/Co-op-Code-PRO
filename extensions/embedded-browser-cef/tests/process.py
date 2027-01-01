"""Exercise the installed executable over anonymous pipes, including independent parent EOF."""

import json
import os
import subprocess
import sys

binary = sys.argv[1]
command = [binary, "--remote-debugging-pipe"]


def encode(message):
    return json.dumps(message).encode("utf-8") + b"\0"


def exchange(messages):
    data = b"".join(map(encode, messages))
    run = subprocess.run(command, input=data, stdout=subprocess.PIPE, check=True)
    frames = run.stdout.split(b"\0")
    assert frames.pop() == b""
    return list(map(json.loads, frames))


def request(index, method, session=None, **params):
    message = dict(id=index, method=method, params=params)
    if session:
        message["sessionId"] = session
    return message


def round_trip():
    if os.name == "nt":
        with open(binary, "rb") as pe:
            pe.seek(0x3c)
            optional = int.from_bytes(pe.read(4), "little") + 24
            pe.seek(optional + 68)
            assert int.from_bytes(pe.read(2), "little") == 2, "expected Windows GUI subsystem"
    assert subprocess.check_output([binary, "--protocol-version"]).strip() == b"1"
    for flag in ["--adapter-luid=0:2147483648", "--adapter-luid=-1:0", "--adapter-luid=1:"]:
        assert subprocess.run(command + [flag], input=b"").returncode == 2
    if len(sys.argv) > 2 and sys.argv[2] == "ON":
        assert subprocess.run(command + ["--remote-debugging-port=0"], input=b"").returncode == 2
        return
    large = exchange([request(1000000000, "Browser.getVersion")])[0]["id"]
    assert isinstance(large, int) and large == 1000000000
    for flag in ["--remote-debugging-port", "--remote-debugging-port=0"]:
        assert subprocess.run(command + [flag], input=b"").returncode == 2
    for frame in [b"{}", b"{]\0", b"\0", b'"\xff"\0']:
        assert subprocess.run(command, input=frame).returncode == 4

    url = 'https://example.test/a?b="\\\U0001f600'
    cookie = dict(name="key", value="abc\u0000xyz", domain="example.test", path="/")
    session = "session-2"
    replies = exchange([
        request(1, "Browser.getVersion"),
        request(2, "Target.createTarget", url="about:blank"),
        request(3, "Target.attachToTarget", targetId="target-1", flatten=True),
        request(4, "Page.enable", session),
        request(5, "Page.navigate", session, url=url),
        request(6, "Runtime.evaluate", session, expression="window.scrollTo(5, 900);"),
        request(7, "Target.createTarget", url="https://other.test/"),
        request(8, "Runtime.evaluate", session, expression="window.scrollY"),
        request(9, "Runtime.evaluate", expression="scrollY"),
        request(10, "Accessibility.getFullAXTree", session),
        request(11, "Network.setCookies", session, cookies=[cookie]),
        request(12, "Network.setCookies", cookies=[dict(cookie, value="changed"), {}]),
        request(13, "Network.getAllCookies"),
        request(14, "Emulation.setDeviceMetricsOverride", session, width=640, height=480,
                deviceScaleFactor=1.25, mobile=False),
        request(15, "Runtime.evaluate", session, expression="devicePixelRatio"),
        request(16, "Page.navigate", "unknown", url=url),
        request(17, "Unsupported"),
        request(18, "Coop.setZoomFactor", session, zoomFactor=2),
        request(19, "Runtime.evaluate", session, expression="devicePixelRatio"),
        request(20, "Runtime.evaluate", session, expression="innerWidth"),
        request(21, "Coop.setZoomFactor", session, zoomFactor=0),
        request(22, "Coop.setZoomFactor", session, zoomFactor=1),
        request(23, "Runtime.evaluate", session, expression="devicePixelRatio"),
    ])
    surfaces = [r for r in replies if r.get("method") == "Coop.osrSurfaceFrame"]
    replies = [r for r in replies if r.get("method") != "Coop.osrSurfaceFrame"]
    mode = replies[0]["result"]["cefMode"]
    assert mode == "standalone-protocol-fallback"
    assert [e["params"]["width"] for e in surfaces] == [800, 640]
    assert all(e["sessionId"] == session and e["params"]["synthetic"] for e in surfaces)
    assert all(e["params"]["targetId"] == "target-1" for e in surfaces)
    event = replies.pop(5)
    assert event["method"] == "Page.frameNavigated" and event["sessionId"] == session
    assert event["params"]["frame"]["url"] == url
    assert [r["id"] for r in replies] == list(range(1, 24))
    assert replies[0]["result"]["protocolVersion"] == "1.3"
    assert replies[1]["result"]["targetId"] == "target-1"
    assert replies[2]["result"]["sessionId"] == session
    assert replies[4]["result"]["frameId"] == "target-1"
    assert replies[7]["sessionId"] == session and replies[7]["result"]["result"]["value"] == 900
    assert replies[8]["result"]["result"]["value"] == 0
    assert replies[9]["result"]["nodes"][0]["name"]["value"] == url
    assert replies[11]["error"]["code"] == -32602
    assert replies[12]["result"]["cookies"] == [cookie]
    assert replies[14]["result"]["result"]["value"] == 1.25
    assert replies[15]["error"]["code"] == -32001
    assert replies[16]["error"]["code"] == -32601
    assert replies[17]["result"] == {}
    assert replies[18]["result"]["result"]["value"] == 2.5
    assert replies[19]["result"]["result"]["value"] == 256
    assert replies[20]["error"]["code"] == -32602
    assert replies[21]["result"] == {}
    assert replies[22]["result"]["result"]["value"] == 1.25


def watchdog(close_control):
    reader, writer = os.pipe()
    output, sender = os.pipe()
    if os.name == "nt":
        import msvcrt
        handles = [msvcrt.get_osfhandle(fd) for fd in (reader, sender)]
        for handle in handles:
            os.set_handle_inheritable(handle, True)
        startup = subprocess.STARTUPINFO()
        startup.lpAttributeList = {"handle_list": handles}
        options = dict(startupinfo=startup)
        args = command + [f"--cdp-in-handle={handles[0]}", "--cdp-out-handle", hex(handles[1])]
    else:
        if close_control and (reader, writer) == (3, 4):
            writer = os.dup(writer)
            os.dup2(sender, 4)
            os.close(sender)
            sender = 4
        options = dict(pass_fds=(reader, sender))
        args = command + [f"--cdp-in-handle={reader}", "--cdp-out-handle", str(sender)]
        if (reader, sender) == (3, 4):
            args = command
    with subprocess.Popen(args, stdin=subprocess.PIPE, **options) as child:
        os.close(reader)
        os.close(sender)
        try:
            os.write(writer, encode(request(1, "Browser.getVersion")))
            response = bytearray()
            while True:
                char = os.read(output, 1)
                assert char, "premature pipe EOF"
                if char == b"\0":
                    break
                response.extend(char)
            assert json.loads(response)["id"] == 1
            if close_control:
                child.stdin.close()
            else:
                os.close(writer)
                writer = None
            assert child.wait(timeout=20) == 0
        finally:
            if child.poll() is None:
                child.kill()
            os.close(output)
            if writer is not None:
                os.close(writer)


def blocked_output():
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            child.stdin.write(encode(request(1, "Runtime.evaluate", expression='"' + 'x' * 1048576 + '"')))
            child.stdin.close()
            assert child.wait(timeout=5) != 0, "a stalled write must fail the connection"
        finally:
            if child.poll() is None:
                child.kill()


if len(sys.argv) < 3 or sys.argv[2] == "OFF":
    blocked_output()
round_trip()
watchdog(True)
watchdog(False)
