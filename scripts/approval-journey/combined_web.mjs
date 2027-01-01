window.combinedReady = (async () => {
  const documentId = await window.desktopStabilityReady;
  const bridge = window.desktopBridge;
  const projectId = "combined-project";
  const threadId = "combined-thread";
  const report = { documentId };
  window.desktopCombinedReport = report;
  const publish = async (step) => {
    report.step = step;
    const settings = await bridge.getClientSettings();
    await bridge.setClientSettings({
      ...settings,
      desktopStability: window.desktopStabilityReport,
      combined: report,
    });
  };
  const check = (condition, why) => {
    if (!condition) throw Error(why);
  };
  const wait = async (reason, probe) => {
    const until = performance.now() + 30000;
    while (performance.now() < until) {
      const value = await probe();
      if (value) return value;
      await new Promise((resolve) => setTimeout(resolve, 60));
    }
    throw Error("Timeout " + reason);
  };
  let socket;
  try {
    const headers = { Authorization: "Bearer " + (await bridge.getLocalEnvironmentBearerToken()) };
    const request = async (path, method = "GET") => {
      const res = await fetch(path, {
        method,
        headers,
        cache: "no-store",
        signal: AbortSignal.timeout(10000),
      });
      check(res.ok, path + " " + res.status);
      return res.json();
    };
    const snapshot = async (id = threadId) =>
      (await request("/api/orchestration/threads/" + encodeURIComponent(id) + "/bounded"))
        .projection;
    const url = new URL("/ws", (await bridge.readLocalEnvironmentBootstraps())[0].wsBaseUrl);
    url.searchParams.set(
      "wsTicket",
      (await request("/api/auth/websocket-ticket/rpc", "POST")).ticket,
    );
    url.searchParams.set("orchestrationProtocol", "2");
    socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.onopen = resolve;
      socket.onerror = () => reject(Error("WebSocket open"));
    });
    function rpc(payload, tag = "orchestration.dispatchCommand", handleChunk) {
      const id = crypto.randomUUID();
      return new Promise((resolve, reject) => {
        let writes = Promise.resolve();
        socket.onmessage = ({ data }) => {
          const message = JSON.parse(data);
          if (message.requestId !== id) return;
          if (message._tag === "Chunk") {
            writes = writes
              .then(async () => {
                for (const value of message.values) await handleChunk(value);
                socket.send(JSON.stringify({ _tag: "Ack", requestId: id }));
              })
              .catch(reject);
          } else if (message.exit?._tag === "Success") {
            writes.then(resolve, reject);
          } else
            reject(
              Error(tag + " " + payload.type + " " + JSON.stringify(message.exit).slice(0, 300)),
            );
        };
        socket.onclose = () => reject(Error("WebSocket closed during " + tag));
        socket.send(
          JSON.stringify({
            _tag: "Request",
            id,
            tag,
            payload: handleChunk ? payload : { ...payload, commandId: id },
            headers: [],
          }),
        );
      });
    }

    // A browser crash can precede Chromium's next localStorage flush. Only an
    // absent server projection authorizes the initial project creation.
    const existing = await fetch("/api/orchestration/threads/" + threadId + "/bounded", {
      headers,
      cache: "no-store",
      signal: AbortSignal.timeout(10000),
    });
    check(existing.status === 404 || existing.ok, "startup projection " + existing.status);
    report.recovery = existing.ok;
    if (report.recovery) {
      const { projection } = await existing.json();
      check(projection.thread.projectId === projectId, "unexpected recovered project");
    } else {
      await rpc(
        {
          type: "project.create",
          projectId,
          title: "Combined project",
          workspaceRoot: COMBINED_WORKSPACE,
        },
        "projects.mutate",
      );
      const modelSelection = { instanceId: "codex", model: "gpt-6-astra" };
      await rpc({
        type: "thread.create",
        threadId,
        projectId,
        providerInstanceId: "codex",
        title: "Combined journey",
        interactionMode: "default",
        runtimeMode: "approval-required",
        modelSelection,
      });
      const dispatch = (text) =>
        rpc({
          type: "message.dispatch",
          threadId,
          text,
          messageId: crypto.randomUUID(),
          createdBy: "user",
          creationSource: "web",
          attachments: [],
          modelSelection,
          dispatchMode: { type: "start_immediately" },
        });
      const button = await wait("thread button", () =>
        [...document.querySelectorAll("button")].find(
          (b) => b.textContent.includes("Combined journey") && b.getClientRects().length,
        ),
      );
      button.click();
      await wait("thread mounted", () =>
        document.querySelector("main h2")?.textContent.includes("Combined journey"),
      );
      await dispatch("COMBINED_BEGIN");
      await publish("dispatched");
      const command = await wait("two active workers and command", async () => {
        const p = await snapshot();
        const active = p.subagents.filter(
          (s) => s.status === "running" && s.origin === "app_owned",
        );
        if (active.length !== 2) return;
        for (const worker of active) {
          const child = await snapshot(worker.childThreadId);
          const item = child.turnItems.find(
            (i) => i.type === "command_execution" && i.status === "running",
          );
          if (item) return { threadId: worker.childThreadId, itemId: item.id };
        }
      });
      report.command = command;
      const partial = "Blocking waiting for fi";
      const locked = partial + "le lock on build directory token=PRIVATE_SENTINEL\n";
      const full = locked + "Compiling combined\n";
      const stages = new Map([
        ["", "subscribed"],
        [partial, "partial"],
        [locked, "locked"],
        [full, "compiling"],
      ]);
      let output = "";
      report.chunks = [];
      await rpc(command, "orchestration.subscribeCommandOutput", async (value) => {
        check(!value.truncated, "truncated command output");
        output = value.kind === "append" ? output + value.text : value.text;
        check(full.startsWith(output), "bad output");
        report.chunks.push({ kind: value.kind, running: value.running, length: output.length });
        if (!value.running) {
          check(value.kind === "replace" && output === full, "wrong final stream");
          return;
        }
        if (stages.has(output)) await publish(stages.get(output));
      });
      check(report.chunks.at(-1).running === false, "no terminal chunk");
      await publish("terminal");

      const checkpoint = async (ordinal) =>
        wait("checkpoint " + ordinal, async () => {
          const p = await snapshot();
          const row = p.checkpoints.find((c) => c.appRunOrdinal === ordinal);
          if (!row) return;
          check(row.status === "ready", "missing git checkpoint " + ordinal);
          check(
            p.telemetry.turnCount === ordinal && p.telemetry.totalOutputTokens === ordinal * 60,
            "prior telemetry",
          );
          return row;
        });
      const retained = await checkpoint(1);
      await wait("assistant text", () => document.body.innerText.includes("Combined reply"));
      await dispatch("COMBINED_DISCARD");
      await checkpoint(2);
      await publish("checkpoint");
      await rpc({
        type: "checkpoint.rollback",
        threadId,
        checkpointId: retained.id,
        scopeId: retained.scopeId,
        restoreFiles: false,
      });
    }
    const projection = await wait("rollback", async () => {
      const p = await snapshot();
      check(
        !p.thread.rollbackFailure,
        "rollback failed " + JSON.stringify(p.thread.rollbackFailure),
      );
      return p.runs.some((r) => r.status === "rolled_back") && p;
    });
    const counts = projection.telemetry;
    check(
      counts.turnCount === 1 &&
        counts.timedOutputTokens === 60 &&
        counts.totalOutputTokens === 60 &&
        counts.totalInputTokens === 240 &&
        counts.totalCachedInputTokens === 50 &&
        counts.totalOutputDurationMs > 0,
      "wrong post-rollback telemetry " + JSON.stringify(counts),
    );
    report.outputDurationMs = counts.totalOutputDurationMs;
    report.tokens = counts.totalOutputTokens;
    report.runs = projection.runs.map((r) => r.status);
    check(report.runs.length === 2 && report.runs.includes("completed"), "unexpected wake");
    report.workers = projection.subagents.map((s) => ({
      taskId: s.id,
      threadId: s.childThreadId,
      status: s.status,
      delivery: s.completionDelivery?.state,
    }));
    check(report.workers.length === 2, "worker count");
    for (const worker of report.workers) {
      check(
        ["cancelled", "interrupted"].includes(worker.status) && worker.delivery === "disposed",
        "unexpected worker " + JSON.stringify(worker),
      );
      const child = await snapshot(worker.threadId);
      check(
        child.runs.length === 1 && ["cancelled", "interrupted"].includes(child.runs[0].status),
        "child still active",
      );
    }
    await publish("ready");
  } catch (error) {
    report.error = String(error.message).slice(0, 500);
    await publish("failed");
    return report;
  } finally {
    socket?.close();
  }
  if (!report.recovery && window.runDesktopPanels) await window.runDesktopPanels();
  return report;
})();
