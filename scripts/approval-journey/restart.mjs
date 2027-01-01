// This script runs in each real WebView2 document, before navigation completes.
const bridge = window.desktopBridge;
const workspaceRoot = document.currentScript.dataset.workspace;
const boot = bridge.getLocalEnvironmentBootstraps()[0];
const topologyChanged = new Promise((resolve) =>
  bridge.onLocalEnvironmentBootstrapsChanged(() => resolve(true)),
);

async function observeThread(ws, generation) {
  const projectId = "project-restart";
  const threadId = "thread-restart-" + generation;
  const title = "Restart credentials " + generation;
  const rpc = (tag, payload) =>
    new Promise((resolve, reject) => {
      const id = crypto.randomUUID();
      ws.onmessage = ({ data }) => {
        const frame = JSON.parse(data);
        if (frame.requestId !== id) return;
        if (frame.exit?._tag === "Success") resolve(frame.exit.value);
        else reject(Error(tag + " failed"));
      };
      ws.onclose = () => reject(Error("socket closed during " + tag));
      ws.send(JSON.stringify({ _tag: "Request", id, tag, payload, headers: [] }));
    });
  if (generation === 0) {
    await rpc("projects.mutate", {
      commandId: crypto.randomUUID(),
      type: "project.create",
      projectId,
      title: "Restart fixture",
      workspaceRoot,
    });
  }
  await rpc("orchestration.dispatchCommand", {
    commandId: crypto.randomUUID(),
    type: "thread.create",
    projectId,
    threadId,
    title,
    providerInstanceId: "codex",
    runtimeMode: "approval-required",
    interactionMode: "default",
    modelSelection: { instanceId: "codex", model: "gpt-6-astra" },
  });
  const threadIds = Array.from({ length: generation + 1 }, (_, i) => "thread-restart-" + i);
  const titles = await rpc("orchestration.getThreadTitles", { threadIds });
  if (threadIds.some((id, i) => titles[id] !== "Restart credentials " + i))
    throw Error("wrong thread projection");
  ws.close();
  // The shipped client must establish its own session and render the thread too.
  await new Promise((resolve) => {
    const observer = new MutationObserver(check);
    observer.observe(document.body, { subtree: true, childList: true, characterData: true });
    let clicked = false;
    function check() {
      if (document.querySelector("main h2")?.textContent.includes(title)) {
        observer.disconnect();
        resolve();
      } else if (!clicked) {
        const button = [...document.querySelectorAll("button")].find(
          (b) => !b.disabled && b.getClientRects().length && b.textContent.includes(title),
        );
        if (button) {
          clicked = true;
          button.click();
        }
      }
    }
    check();
  });
}

async function exercise() {
  const prior = (await bridge.getClientSettings())?.restartJourney;
  const generation = prior ? prior.generation + 1 : 0;
  const report = { generation, origin: location.origin, documentId: crypto.randomUUID() };
  const mark = async (step) => {
    report.step = step;
    await bridge.setClientSettings({
      ...(await bridge.getClientSettings()),
      restartJourney: report,
    });
  };
  try {
    if (generation > 2 || (prior && prior.step !== "ready" + prior.generation))
      throw Error("unexpected navigation");
    await mark("boot" + generation);
    if (location.hostname !== "127.0.0.1" || boot?.httpBaseUrl !== location.origin)
      throw Error("stale BootSnapshot");
    if (generation > 0) report.topology = await topologyChanged;
    const [live] = await bridge.readLocalEnvironmentBootstraps();
    if (live.httpBaseUrl !== location.origin || live.wsBaseUrl !== boot.wsBaseUrl)
      throw Error("stale live topology");
    const bearer = await bridge.getLocalEnvironmentBearerToken();
    const auth = (path, method = "POST") =>
      fetch(path, {
        method,
        headers: { Authorization: "Bearer " + bearer },
        credentials: "omit",
        cache: "no-store",
      });
    const session = await (await auth("/api/auth/session", "GET")).json();
    if (!session.authenticated || !session.sessionId || session.subject !== "desktop-local")
      throw Error("new bearer rejected");
    // Keep only a fingerprint of the public session id in the test report.
    const digest = await crypto.subtle.digest(
      "SHA-256",
      new TextEncoder().encode(session.sessionId),
    );
    report.session = [...new Uint8Array(digest)].slice(0, 12).join("-");
    if (report.session === prior?.session) throw Error("desktop session was reused");
    const ticket = () => auth("/api/auth/websocket-ticket/rpc");
    const issued = await ticket();
    if (!issued.ok) throw Error("new ticket rejected " + issued.status);
    const url = new URL("/ws", live.wsBaseUrl);
    if (url.host !== location.host || url.protocol !== "ws:") throw Error("wrong socket origin");
    url.searchParams.set("wsTicket", (await issued.json()).ticket);
    url.searchParams.set("orchestrationProtocol", "2");
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(Error("new socket failed"));
    });
    await observeThread(socket, generation);
    report.authorized = true;
    if (generation < 2) {
      // SQLite-backed sessions can survive a restart. Revoke this one through
      // the public endpoint so reuse of the previous credential cannot pass.
      if (!(await (await auth("/api/auth/logout")).json()).revoked) throw Error("logout failed");
      report.revokedStatus = (await ticket()).status;
      if (report.revokedStatus !== 401) throw Error("revoked bearer still issued a WS ticket");
    }
    await mark("ready" + generation);
  } catch (error) {
    report.error = String(error.message).slice(0, 140);
    await mark("failed");
  }
}
void exercise();
