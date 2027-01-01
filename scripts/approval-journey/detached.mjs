// Loaded only from the disposable copy of dist prepared by detached.py.
// No app internals, network interception or DevTools socket.
const bridge = window.desktopBridge;
const { workspace, terminalCommand } = JSON.parse(document.currentScript.dataset.fixture);
const threadId = "thread-detached";
const terminal = { threadId, terminalId: "term-1" };
const title = "Detached journey";
const modelSelection = { instanceId: "codex", model: "gpt-6-astra" };

function visible(test) {
  return new Promise((resolve) => {
    const observer = new MutationObserver(check);
    observer.observe(document.body, {
      attributes: true,
      characterData: true,
      childList: true,
      subtree: true,
    });
    function check() {
      const found = test();
      if (found) {
        observer.disconnect();
        resolve(found);
      }
    }
    check();
  });
}

const button = (text) =>
  visible(() =>
    [...document.querySelectorAll("button")].find(
      (b) => !b.disabled && b.getClientRects().length && b.textContent.includes(text),
    ),
  );

async function openSocket() {
  const [origin] = await bridge.readLocalEnvironmentBootstraps();
  if (origin.httpBaseUrl !== location.origin || location.hostname !== "127.0.0.1")
    throw Error("unexpected origin");
  const bearer = await bridge.getLocalEnvironmentBearerToken();
  const ticket = await fetch("/api/auth/websocket-ticket/rpc", {
    method: "POST",
    headers: { Authorization: "Bearer " + bearer },
  });
  if (!ticket.ok) throw Error("ticket " + ticket.status);
  const url = new URL("/ws", origin.wsBaseUrl);
  if (url.host !== location.host) throw Error("unexpected WS host");
  url.searchParams.set("wsTicket", (await ticket.json()).ticket);
  url.searchParams.set("orchestrationProtocol", "2");
  const socket = new WebSocket(url);
  await new Promise((resolve, reject) => {
    socket.onopen = resolve;
    socket.onerror = () => reject(Error("socket"));
  });
  return socket;
}

function client(socket) {
  const pending = new Map();
  const send = (frame) => socket.send(JSON.stringify(frame));
  const request = (tag, payload, accept) =>
    new Promise((resolve, reject) => {
      const id = crypto.randomUUID();
      pending.set(id, { resolve, reject, tag, accept });
      send({ _tag: "Request", id, tag, payload, headers: [] });
    });
  socket.onmessage = ({ data }) => {
    const { _tag, requestId, exit, values } = JSON.parse(data);
    const job = pending.get(requestId);
    if (!job) return;
    if (_tag === "Chunk") {
      send({ _tag: "Ack", requestId });
      const found = values.find(job.accept);
      if (!found) return;
      pending.delete(requestId);
      send({ _tag: "Interrupt", requestId, interruptors: [] });
      job.resolve(found);
    } else if (_tag === "Exit") {
      pending.delete(requestId);
      if (exit._tag === "Success" && !job.accept) job.resolve(exit.value);
      else job.reject(Error("RPC " + job.tag + " " + exit._tag));
    }
  };
  socket.onclose = () => {
    for (const job of pending.values()) job.reject(Error("socket closed during " + job.tag));
  };
  return request;
}

function expectActivity(rpc, pid, activity) {
  return rpc("subscribeTerminalMetadata", {}, (event) =>
    (event.type === "snapshot" ? event.terminals : [event.terminal]).some(
      (row) =>
        row?.threadId === threadId &&
        row.terminalId === terminal.terminalId &&
        row.pid === pid &&
        row.activity === activity,
    ),
  );
}

function output(rpc, marker) {
  let text = "";
  return rpc("terminal.observe", terminal, (event) => {
    if (event.type === "snapshot") text = event.snapshot.history;
    if (event.type === "output") text += event.data;
    return text.includes(marker);
  });
}

async function exercise() {
  const settings = await bridge.getClientSettings();
  const prior = settings?.detachedJourney;
  const report = { origin: location.origin, boot: crypto.randomUUID() };
  const mark = async (step) => {
    report.step = step;
    await bridge.setClientSettings({
      ...(await bridge.getClientSettings()),
      detachedJourney: report,
    });
  };
  try {
    if (prior && prior.step !== "powered") throw Error("unexpected document reload");
    if (prior && prior.origin !== location.origin) throw Error("new server origin");
    await mark(prior ? "resuming" : "starting");
    let socket = await openSocket();
    let rpc = client(socket);
    const mutate = (payload, method = "orchestration.dispatchCommand") =>
      rpc(method, { ...payload, commandId: crypto.randomUUID() });
    const dispatch = (text, deliveryIntent) =>
      mutate({
        type: "message.dispatch",
        threadId,
        messageId: crypto.randomUUID(),
        createdBy: "user",
        creationSource: "web",
        text,
        attachments: [],
        modelSelection,
        dispatchMode: { type: "start_immediately" },
        deliveryIntent,
      });
    const write = (data) =>
      rpc("terminal.write", { ...terminal, expectedPid: report.shellPid, data: data + "\r" });
    if (!prior) {
      const projectId = "project-detached";
      await mutate(
        { type: "project.create", projectId, title: "Detached", workspaceRoot: workspace },
        "projects.mutate",
      );
      await mutate({
        type: "thread.create",
        projectId,
        threadId,
        title,
        providerInstanceId: "codex",
        runtimeMode: "approval-required",
        interactionMode: "default",
        modelSelection,
      });
    }
    (await button(title)).click();
    await visible(() => document.querySelector("main h2")?.textContent.includes(title));
    if (!prior) await dispatch("BEGIN", "auto");
    await button("Cobalt");
    await mark("question");
    if (!prior) {
      const opened = await rpc("terminal.open", { ...terminal, cwd: workspace, shell: "cmd.exe" });
      if (!opened.pid || opened.status !== "running") throw Error("terminal not running");
      report.shellPid = opened.pid;
      await write(terminalCommand);
      await output(rpc, "DETACHED_READY");
      await mark("terminal");
      await expectActivity(rpc, report.shellPid, "running");
      const power = new Promise((resolve) =>
        bridge.onNativeResume((reason) => {
          if (reason === "power") resolve();
        }),
      );
      await mark("running");
      await power;
      // WebView suspension can close the fixture's raw socket. The application's
      // own subscription must independently show the post-wake title update.
      socket.close();
      socket = await openSocket();
      rpc = client(socket);
      const resumedTitle = title + " resumed";
      await mutate({ type: "thread.metadata.update", threadId, title: resumedTitle });
      await visible(() => document.querySelector("main h2")?.textContent.includes(resumedTitle));
      await write("wake");
      await output(rpc, "DETACHED_AWAKE");
      socket.close();
      await mark("powered");
      return;
    }
    // Observe never creates a replacement shell. Both old history and fresh I/O
    // must come from the same terminal that was alive at the crash.
    const { snapshot } = await rpc(
      "terminal.observe",
      terminal,
      (event) => event.type === "snapshot",
    );
    if (snapshot.pid !== prior.shellPid || !snapshot.history.includes("DETACHED_AWAKE"))
      throw Error("terminal history or PID changed");
    report.shellPid = snapshot.pid;
    await write("continue");
    await output(rpc, "DETACHED_RESUMED");
    await expectActivity(rpc, report.shellPid, "approval");
    await mark("approval");
    (await visible(() => document.querySelector("[data-pending-user-input-dismiss]"))).click();
    await visible(() => document.body.innerText.includes("Provider continued."));
    await dispatch("STEER", "steer");
    await visible(() => document.body.innerText.includes("Steer received."));
    await write("finish");
    await output(rpc, "DETACHED_COMPLETE");
    await expectActivity(rpc, report.shellPid, "completed");
    await rpc("terminal.close", terminal);
    socket.close();
    await mark("adopted");
  } catch (error) {
    report.error = String(error.message).slice(0, 140);
    await mark("failed");
  }
}
void exercise();
