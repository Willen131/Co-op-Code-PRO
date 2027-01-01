"""Check the Gemini settings UI and real desktop IPC with two disposable grants.

Run on Windows using python -B scripts/approval-journey/desktop_gemini.py
after building the Release binaries and web assets.
"""
import argparse
import hashlib
import json
from pathlib import Path
import secrets
import socket
import tempfile
import time

import desktop


# Loaded only by the copied web assets on a private Win32 desktop.
DRIVER = r"""
(async () => {
  const bridge = window.desktopBridge;
  const report = { steps: [] };
  const status = () => bridge.manageMobileAccess({ target: "geminiMcp", action: "status" });

  async function mark(step) {
    report.steps.push(step);
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({ ...settings, desktopJourney: report });
  }

  function find(test) {
    return new Promise(resolve => {
      const observer = new MutationObserver(check);
      function check() {
        if (!test()) return;
        observer.disconnect();
        resolve();
      }
      observer.observe(document.body, {
        subtree: true, attributes: true, characterData: true, childList: true,
      });
      check();
    });
  }

  const listener = () => [...document.querySelectorAll("[role=switch]")].find(
    button => /MCP/.test(button.ariaLabel) && !button.disabled,
  );
  const revoke = letter => document.querySelector('button[aria-label*="Sandbox ' + letter + '"]');
  try {
    await mark("bridge");
    const initial = await status();
    if (initial.localPort !== TEST_PORT || initial.listenerEnabled || initial.funnelEnabled ||
        initial.clients.length !== 2) throw Error("Unexpected initial settings");
    await find(() => document.querySelector("button"));
    location.hash = "/settings/gemini-desktop";
    await find(() => listener() && revoke("A") && revoke("B"));
    await mark("settings");
    listener().click();
    await find(() => listener()?.getAttribute("aria-checked") === "true");
    const current = await status();
    report.checks = current.checks;
    await mark("listener-on");
    await find(() => /本机 MCP 已就绪|Local MCP is ready/.test(document.body.innerText));
    const radar = [...document.querySelectorAll("ul")].find(
      el => el.textContent.includes("Tailscale Funnel") && el.textContent.includes("HTTPS"),
    );
    if (!radar || radar.children.length !== 5 || radar.querySelector(".bg-destructive") ||
        current.checks.listener !== "ready" || current.checks.workspace !== "ready" ||
        current.funnelEnabled) throw Error("Incorrect local health state");
    await mark("local-ready");
    revoke("A").click();
    await find(() => !revoke("A") && revoke("B") && !revoke("B").disabled);
    const revoked = await status();
    report.remaining = revoked.clients.map(client => client.name);
    if (report.remaining.join(",") !== "Sandbox B") throw Error("Incorrect revocation");
    await mark("revoked-one");
    listener().click();
    await find(() => listener()?.getAttribute("aria-checked") === "false");
    if ((await status()).listenerEnabled) throw Error("Listener still active");
    await mark("off");
  } catch (error) {
    report.error = String(error.message).slice(0, 160);
    await mark("failed");
  }
})();
"""


def seed_grants(home: Path) -> Path:
    # No client ever receives a usable token. OAuth issuance is covered by the HTTP suite.
    clients = {}
    for letter in "AB":
        digest = hashlib.sha256(secrets.token_bytes(32)).hexdigest()
        clients[digest] = dict(id=secrets.token_hex(12), name="Sandbox " + letter,
                               level="read-only", expiresAtMs=int(time.time() * 1000) + 600_000)
    path = home / "userdata/external-mcp-grants.json"
    path.write_text(json.dumps(dict(clients=clients, disabled_static=[])), "utf8")
    return path


def run(folder: Path, binaries: Path, dist: Path):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    assert port != 3774
    args = argparse.Namespace(desktop=binaries / "coop-desktop.exe",
                              server=binaries / "coop-server.exe", dist=dist)
    home, app, server, assets = desktop.prepare(folder, args)
    (assets / "journey.js").write_text(DRIVER.replace("TEST_PORT", str(port)), "utf8")
    shared = folder / "local-project"
    shared.mkdir()
    prefs = dict(listenerEnabled=False, funnelEnabled=False, workspaceMode="folders",
                 folders=[str(shared)])
    (home / "userdata/external-mcp-access.json").write_text(json.dumps(prefs), "utf8")
    grants = seed_grants(home)
    name = "CoopJourney" + secrets.token_hex(8)
    scene = desktop.USER.CreateDesktopW(name, None, None, 0, 0x000F01FF, None)
    if not scene:
        raise desktop.c.WinError(desktop.c.get_last_error())
    try:
        duration = 21_000
        info = desktop.launch(name, home, app, server, assets, duration, external_port=port)
        result = desktop.observe(scene, info, home, duration)
    finally:
        desktop.USER.CloseDesktop(scene)
    shutdown = {key: result[key] for key in ("exitCode", "survivingChildren", "elapsedMs")}
    survivors = set(result["survivingChildren"])
    if survivors:
        shutdown["processes"] = {child["pid"]: child["name"] for sample in result["samples"]
                                 for child in sample["children"] if child["pid"] in survivors}
    print(json.dumps(shutdown), flush=True)
    doc = json.loads((home / "userdata/client-settings.json").read_text("utf8"))
    report = doc.get("settings", doc).get("desktopJourney", {})
    print(json.dumps(report), flush=True)
    assert report["steps"] == ["bridge", "settings", "listener-on", "local-ready", "revoked-one", "off"]
    clients = json.loads(grants.read_text("utf8"))["clients"]
    assert [grant["name"] for grant in clients.values()] == ["Sandbox B"]
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", port))
    assert result["exitCode"] == 0 and not survivors, shutdown


if __name__ == "__main__":
    if not __debug__ or desktop.USER is None:
        raise SystemExit("Requires Windows, WebView2 and Python assertions.")
    root = desktop.ROOT
    with tempfile.TemporaryDirectory(prefix="coop-desktop-settings-") as directory:
        run(Path(directory), root / "target/release", root / "apps/web/dist")
    print("WebView2 local health, single-client revoke and listener shutdown passed.")
