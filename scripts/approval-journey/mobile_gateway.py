"""Loopback desktop bootstrap and proof-bound phone client for mobile_recovery.py."""
import base64
from contextlib import contextmanager
import hashlib
import hmac
import http.client
import json
import os
import queue
import secrets
import shutil
import socket
import subprocess
import threading
import time

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, utils
from websockets.sync.client import connect

from run import ROOT

TAILNET = "journey.example.ts.net"
ORIGIN = f"https://{TAILNET}"
LOGIN = "journey@example.invalid"
FORWARDED = {"Host": TAILNET, "Origin": ORIGIN, "X-Forwarded-Proto": "https",
             "Tailscale-User-Login": LOGIN}
TICKET = "/api/auth/websocket-ticket"
EXCHANGE = "/api/auth/browser-session"


@contextmanager
def gateway(server, home, *, restart=False, with_git=False):
    """Restore a saved mapping without invoking Tailscale or exposing a listener."""
    assert home.resolve(strict=True).is_relative_to(ROOT / ".tmp")
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    prefs = home / "userdata/mobile-access.json"
    if restart:
        settings = json.loads(prefs.read_text(encoding="utf-8"))
        assert settings["enabled"] and settings["mapping"]["origin"] == ORIGIN
        settings["mapping"]["port"] = port
    else:
        prefs.parent.mkdir()
        settings = dict(enabled=True, autoClose=False,
                        mapping=dict(origin=ORIGIN, login=LOGIN, port=port))
    prefs.write_text(json.dumps(settings), encoding="utf-8")
    token, secret = secrets.token_hex(32), secrets.token_hex(32)
    config = dict(mode="desktop", coopHome=str(home), host="127.0.0.1", port=port,
                  noBrowser=True, desktopMobileAccess=True, desktopBootstrapToken=token,
                  desktopBootstrapSecret=secret, staticAssetsDir=str(ROOT / "apps/web/dist"))
    env = {k: os.environ[k] for k in ("SystemRoot", "windir", "SystemDrive", "COMSPEC")
           if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME",
                "TEMP", "TMP", "PATH"):
        env[key] = str(home)
    if os.name == "nt":
        env.update(HOMEDRIVE=home.drive, HOMEPATH=str(home)[len(home.drive):],
                   PSModuleAnalysisCachePath=str(home / "PSModuleAnalysisCache"))
    if with_git:
        git = shutil.which("git")
        assert git
        env.update(PATH=os.path.dirname(git), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    with (home / "server.log").open("wb") as log, subprocess.Popen(
        [str(server), "serve", "--home-dir", str(home), "--no-seed", "--bootstrap-fd", "0"],
        cwd=home, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    ) as child:
        try:
            child.stdin.write((json.dumps(config) + "\n").encode())
            child.stdin.close()
            frames = queue.Queue(maxsize=1)
            threading.Thread(target=lambda: frames.put(child.stdout.readline()), daemon=True).start()
            ready = json.loads(frames.get(timeout=20))
            assert ready["type"] == "serverReady"
            assert ready["port"] == port and ready["host"] == "127.0.0.1"
            print(f"Loopback pid={child.pid} port={port}", flush=True)
            yield Desktop(port, token, secret)
            assert child.poll() is None
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=10)
    assert b"panicked at" not in (home / "server.log").read_bytes()


def b64(data):
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def proof(key, method, path, token=None):
    numbers = key.public_key().public_numbers()
    jwk = dict(kty="EC", crv="P-256", x=b64(numbers.x.to_bytes(32, "big")),
               y=b64(numbers.y.to_bytes(32, "big")))
    header = dict(typ="dpop+jwt", alg="ES256", jwk=jwk)
    claims = dict(jti=secrets.token_hex(16), htm=method, htu=ORIGIN + path.split("?")[0],
                  iat=int(time.time()))
    if token:
        claims["ath"] = b64(hashlib.sha256(token.encode()).digest())
    data = ".".join(b64(json.dumps(obj).encode()) for obj in (header, claims))
    signature = key.sign(data.encode(), ec.ECDSA(hashes.SHA256()))
    r, s = utils.decode_dss_signature(signature)
    return data + "." + b64(r.to_bytes(32, "big") + s.to_bytes(32, "big"))


class Desktop:
    def __init__(self, port, token, secret):
        self.port = port
        self.address = f"127.0.0.1:{port}"
        self.token = token
        self.admin = {"Authorization": f"Bearer {token}"}
        control = hmac.new(secret.encode(), b"coop-desktop-mobile-access", "sha256").hexdigest()
        self.control = {"Authorization": f"Bearer {control}"}

    def raw_http(self, path, body, headers):
        conn = http.client.HTTPConnection(self.address, timeout=10)
        try:
            data = json.dumps(body) if body is not None else None
            conn.request("POST" if data else "GET", path, data,
                         {"Content-Type": "application/json", **(headers or self.admin)})
            response = conn.getresponse()
            return response.status, response.read()
        finally:
            conn.close()

    def http(self, path, body=None, headers=None, status=200):
        actual, raw = self.raw_http(path, body, headers)
        assert actual == status, (path.split("?")[0], actual, status)
        return json.loads(raw) if status == 200 else None

    def command(self, action, **fields):
        return self.http("/api/desktop/mobile-access", dict(action=action, **fields), self.control)

    def socket(self, headers=None, query=""):
        # Explicit TCP destination even when the handshake uses a simulated Host.
        headers = dict(headers or self.admin)
        host = headers.pop("Host", self.address)
        tcp = socket.create_connection(("127.0.0.1", self.port), 5)
        return connect(f"ws://{host}/ws?orchestrationProtocol=2{query}", sock=tcp,
                       additional_headers=headers, proxy=None, close_timeout=3, open_timeout=5)

    def credential(self):
        url = self.command("pair")["pairing"]["url"]
        prefix = ORIGIN + "/pair#token="
        assert url.startswith(prefix)
        return url[len(prefix):]


class Phone:
    def __init__(self, desktop, key=None):
        self.desktop = desktop
        self.key = key or ec.generate_private_key(ec.SECP256R1())
        credential = desktop.credential()
        session = self.exchange(credential)
        assert session["subject"] == "mobile-access"
        assert session["sessionMethod"] == "dpop-access-token"
        self.sid = session["sessionId"]
        self.token = session["token"]
        self.exchange(credential, status=401)

    def exchange(self, credential, status=200):
        headers = {**FORWARDED, "DPoP": proof(self.key, "POST", EXCHANGE)}
        return self.desktop.http(EXCHANGE, dict(credential=credential), headers, status)

    def headers(self, method, path):
        return {**FORWARDED, "Authorization": "DPoP " + self.token,
                "DPoP": proof(self.key, method, path, self.token)}

    def http(self, path, body=None, status=200):
        return self.desktop.http(path, body, self.headers("GET" if body is None else "POST", path), status)

    def socket(self, ticket=None):
        if ticket is None:
            value = self.http(TICKET, {})
            assert value["jktBound"]
            ticket = value["ticket"]
        headers = {**FORWARDED, "DPoP": proof(self.key, "GET", "/ws", ticket)}
        return self.desktop.socket(headers, "&wsTicket=" + ticket)
