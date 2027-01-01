// Appended to the disposable desktop fixture. The combined scenario calls this once
// after creating combined-project and combined-thread and releasing its command gates.
window.runDesktopPanels = async () => {
  const fixture = DESKTOP_PANELS_FIXTURE;
  const bridge = window.desktopBridge;
  const preview = bridge.preview;
  const terminal = { threadId: "combined-thread", terminalId: "combined-panels" };
  const tab = "combined-preview";
  const report = { activity: [] };
  async function mark(step) {
    report.step = step;
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({
      ...settings,
      desktopStability: window.desktopStabilityReport,
      combined: window.desktopCombinedReport,
      desktopPanels: report,
    });
  }

  let socket;
  let created = false;
  // Only one outstanding request. A terminal observation begins with its snapshot.
  function rpc(tag, payload, accept) {
    const id = crypto.randomUUID();
    const send = (frame) => socket.send(JSON.stringify(frame));
    return new Promise((resolve, reject) => {
      socket.onclose = () => reject(Error("socket closed during " + tag));
      socket.onmessage = ({ data }) => {
        const frame = JSON.parse(data);
        if (frame.requestId !== id) return;
        if (frame._tag === "Chunk") {
          send({ _tag: "Ack", requestId: id });
          const found = frame.values.find(accept);
          if (!found) return;
          send({ _tag: "Interrupt", requestId: id, interruptors: [] });
          resolve(found);
        } else if (frame._tag === "Exit") {
          if (!accept && frame.exit._tag === "Success") resolve(frame.exit.value);
          else reject(Error("RPC " + tag + " " + JSON.stringify(frame.exit).slice(0, 360)));
        }
      };
      send({ _tag: "Request", id, tag, payload, headers: [] });
    });
  }

  async function read(pattern) {
    let text = "";
    let match;
    await rpc("terminal.observe", terminal, (event) => {
      if (event.type === "snapshot") text = event.snapshot.history;
      if (event.type === "output") text += event.data;
      match = text.match(pattern);
      return Boolean(match);
    });
    return match;
  }

  async function expectActivity(activity) {
    await rpc("subscribeTerminalMetadata", {}, (event) =>
      (event.type === "snapshot" ? event.terminals : [event.terminal]).some(
        (row) =>
          row?.threadId === terminal.threadId &&
          row.terminalId === terminal.terminalId &&
          row.pid === report.shellPid &&
          row.activity === activity,
      ),
    );
    report.activity.push(activity);
  }

  const write = (line) =>
    rpc("terminal.write", { ...terminal, expectedPid: report.shellPid, data: line + "\r" });
  try {
    await mark("starting");
    const [boot] = await bridge.readLocalEnvironmentBootstraps();
    const url = new URL("/ws", boot.wsBaseUrl);
    if (
      location.hostname !== "127.0.0.1" ||
      location.origin !== boot.httpBaseUrl ||
      url.host !== location.host ||
      url.protocol !== "ws:"
    )
      throw Error("unexpected origin");
    const bearer = await bridge.getLocalEnvironmentBearerToken();
    const issued = await fetch("/api/auth/websocket-ticket/rpc", {
      method: "POST",
      headers: { Authorization: "Bearer " + bearer },
    });
    if (!issued.ok) throw Error("ticket " + issued.status);
    url.searchParams.set("wsTicket", (await issued.json()).ticket);
    url.searchParams.set("orchestrationProtocol", "2");
    socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(Error("panel socket failed"));
    });
    try {
      const opened = await rpc("terminal.open", {
        ...terminal,
        cwd: fixture.workspace,
        shell: "cmd.exe",
      });
      if (!opened.pid || opened.status !== "running") throw Error("PTY unavailable");
      report.shellPid = opened.pid;
      await write(fixture.command);
      const [, port, pid] = await read(/PANELS_SERVER=(\d+),(\d+)\./);
      report.workerPid = Number(pid);
      await expectActivity("running");
      await write("block");
      await read(/PANELS_APPROVAL/);
      await expectActivity("approval");
      await mark("approval");
      report.resources = await rpc("server.getHostResources", {});
      const endpoint = "http://127.0.0.1:" + port + "/panels";
      await preview.createTab(tab, { nativeSlot: true, profileId: "incognito", zoomFactor: 1 });
      created = true;
      await preview.nativeSurface.setBounds(
        tab,
        { x: 60, y: 80, width: 700, height: 420 },
        true,
        0,
        1,
        devicePixelRatio,
      );
      const loaded = new Promise((resolve, reject) => {
        const stop = preview.onStateChange((id, state) => {
          if (id !== tab || !state.navStatus?.url?.startsWith(endpoint)) return;
          stop();
          if (state.navStatus.code) reject(Error("preview failed " + state.navStatus.code));
          else resolve();
        });
      });
      await preview.navigate(tab, endpoint + "?token=query-secret#hash-secret");
      await loaded;
      const selection = preview.pickElement(tab);
      await read(/PANELS_PICKER_MOUNTED/);
      await mark("picking");
      const result = await selection;
      if (
        result?.submission !== "attach" ||
        result.annotation.elements.length !== 1 ||
        result.annotation.pageUrl !== endpoint ||
        JSON.stringify(result).includes("-secret")
      )
        throw Error("invalid or unsanitized annotation");
      const { element } = result.annotation.elements[0];
      report.selector = element.selector;
      report.component = element.componentName;
      await preview.closeTab(tab);
      created = false;
      await write("finish");
      await read(/PANELS_COMPLETE/);
      await expectActivity("completed");
    } finally {
      if (created) await preview.closeTab(tab);
      if (report.shellPid) await rpc("terminal.close", terminal);
      socket.close();
    }
    await mark("finished");
  } catch (error) {
    report.error = String(error.message).slice(0, 400);
    await mark("failed");
    throw error;
  }
};
