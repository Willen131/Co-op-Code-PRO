// Installed only in a disposable copy of the bundle. The real coordinator announces readiness.
window.desktopStabilityReady = (async () => {
  const bridge = window.desktopBridge;
  const report = { documentId: crypto.randomUUID(), origin: location.origin, opens: [] };
  window.desktopStabilityReport = report;
  let writes = Promise.resolve();
  const publish = () => {
    writes = writes.then(async () => {
      const settings = await bridge.getClientSettings();
      await bridge.setClientSettings({ ...settings, desktopStability: report });
    });
    return writes;
  };
  // The app can persist onboarding preferences while opening the workspace.
  // Publish the receipt again on navigation after the project has been selected.
  window.addEventListener("hashchange", () => {
    if (report.opens.length) void publish();
  });
  bridge.appActivation.onRequest((request) => {
    if (request.type === "open-workspace") {
      report.opens.push(request.workspaceRoot);
      void publish();
    }
  });
  try {
    const [live] = await bridge.readLocalEnvironmentBootstraps();
    if (location.hostname !== "127.0.0.1" || live.httpBaseUrl !== location.origin)
      throw Error("unexpected bootstrap");
    const bearer = await bridge.getLocalEnvironmentBearerToken();
    const response = await fetch("/api/auth/session", {
      headers: { Authorization: "Bearer " + bearer },
      credentials: "omit",
      cache: "no-store",
    });
    const session = await response.json();
    if (!response.ok || !session.authenticated || session.subject !== "desktop-local")
      throw Error("session rejected");
    // Wait for the bundled app to mount in the new document as well.
    await new Promise((resolve) => {
      const observer = new MutationObserver(check);
      function check() {
        if (document.querySelector("#root button, #root main")) {
          observer.disconnect();
          resolve();
        }
      }
      observer.observe(document.body, { subtree: true, childList: true });
      check();
    });
    report.ready = true;
  } catch (error) {
    report.error = String(error.message).slice(0, 100);
  }
  await publish();
  return report.documentId;
})();
