import type {
  GeminiMcpAccessCommand,
  GeminiMcpAccessState,
  GeminiMcpHealthChecks,
  GeminiMcpToolCallLogEntry,
} from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";
import "~/index.css";
import { act, fakeTimers, render, stubGlobal } from "../../../test/render";
import { GeminiDesktopSettingsPage } from "./GeminiDesktopSettings";

const FIXED_LOG_BASE_MS = 1_735_689_600_000;
const FAR_FUTURE_EXPIRES_MS = 4_102_444_800_000;

function makeChecks(overrides: Partial<GeminiMcpHealthChecks> = {}): GeminiMcpHealthChecks {
  return {
    listener: "disabled",
    tailscale: "ready",
    funnel: "portInUse",
    https: "unchecked",
    workspace: "empty",
    ...overrides,
  };
}

function makeReadyChecks(): GeminiMcpHealthChecks {
  return {
    listener: "ready",
    tailscale: "ready",
    funnel: "ready",
    https: "ready",
    workspace: "ready",
  };
}

function makeState(overrides: Partial<GeminiMcpAccessState> = {}): GeminiMcpAccessState {
  return {
    target: "geminiMcp",
    listenerEnabled: false,
    localPort: 3774,
    funnelEnabled: false,
    funnelPort: 8443,
    autoCloseFunnel: true,
    dnsName: null,
    checks: makeChecks(),
    workspaceMode: "projects",
    folders: [],
    clients: [],
    logs: [],
    ...overrides,
  };
}

function makeLogEntries(): readonly GeminiMcpToolCallLogEntry[] {
  const outcomes: readonly GeminiMcpToolCallLogEntry["outcome"][] = [
    "ok",
    "denied",
    "invalid",
    "error",
  ];
  const tools = [
    "coop_read_workspace",
    "coop_dispatch_task",
    "coop_watch_thread",
    "coop_select_workspace",
  ] as const;
  return Array.from({ length: 10 }, (_, index) => {
    const id = 10 - index;
    const outcome = outcomes[index % outcomes.length] ?? "ok";
    const toolName = tools[index % tools.length] ?? "coop_read_workspace";
    return {
      id,
      timestampMs: FIXED_LOG_BASE_MS + id * 1_000,
      toolName,
      outcome,
      durationMs: index === 0 ? 120 : 1_500 + index * 100,
      responseBytes: index === 0 ? 2_048 : 512 + index * 64,
      truncated: index === 0,
      summary: index === 0 ? "read" : "invalid",
    };
  });
}

function createBridgeHarness(initial: GeminiMcpAccessState, pickedFolders: readonly string[] = []) {
  let current = initial;
  const commands: GeminiMcpAccessCommand[] = [];
  const folderQueue = [...pickedFolders];
  const pickFolder = vi.fn(async (): Promise<string | null> => folderQueue.shift() ?? null);

  const manageMobileAccess = async (
    input: GeminiMcpAccessCommand,
  ): Promise<GeminiMcpAccessState> => {
    commands.push(input);
    switch (input.action) {
      case "status":
        return current;
      case "detect":
        current = { ...current, checks: makeReadyChecks() };
        return current;
      case "autoConfigure": {
        const port = input.port ?? current.funnelPort;
        current = {
          ...current,
          listenerEnabled: true,
          funnelEnabled: true,
          funnelPort: port,
          dnsName: "dev-box.my-net.ts.net",
          checks: makeReadyChecks(),
        };
        return current;
      }
      case "setListener": {
        const { pairing: _cleared, ...withoutPairing } = current;
        current = {
          ...(input.enabled ? current : withoutPairing),
          listenerEnabled: input.enabled,
          funnelEnabled: input.enabled ? current.funnelEnabled : false,
          checks: {
            ...current.checks,
            listener: input.enabled ? "ready" : "disabled",
          },
        };
        return current;
      }
      case "setAutoClose":
        current = { ...current, autoCloseFunnel: input.enabled };
        return current;
      case "setFunnel":
        current = {
          ...current,
          funnelEnabled: input.enabled,
          funnelPort: input.port,
          dnsName: input.enabled ? "dev-box.my-net.ts.net" : current.dnsName,
          checks: {
            ...current.checks,
            funnel: input.enabled ? "ready" : "disabled",
            https: input.enabled ? "ready" : "disabled",
          },
        };
        return current;
      case "setWorkspaceMode":
        current = { ...current, workspaceMode: input.mode };
        return current;
      case "addFolder": {
        const folders = current.folders.includes(input.path)
          ? current.folders
          : [...current.folders, input.path];
        current = {
          ...current,
          folders,
          checks: { ...current.checks, workspace: "ready" },
        };
        return current;
      }
      case "removeFolder": {
        const folders = current.folders.filter((folder) => folder !== input.path);
        current = {
          ...current,
          folders,
          checks: { ...current.checks, workspace: folders.length > 0 ? "ready" : "empty" },
        };
        return current;
      }
      case "pair":
        current = {
          ...current,
          pairing: {
            code: "EDITS-PAIR-4242",
            expiresAtMs: FAR_FUTURE_EXPIRES_MS,
            level: input.level,
          },
        };
        return current;
      case "revokeClient": {
        const { pairing: _notReturned, ...snapshot } = current;
        current = {
          ...snapshot,
          clients: current.clients.filter((client) => client.id !== input.clientId),
        };
        return current;
      }
      case "revokeAll": {
        const { pairing: _cleared, ...withoutPairing } = current;
        current = { ...withoutPairing, clients: [] };
        return current;
      }
      case "clearLogs":
        current = { ...current, logs: [] };
        return current;
    }
  };

  return { commands, pickFolder, manageMobileAccess };
}

it("renders five health checks and runs one-click auto-configure with the selected port", async () => {
  const harness = createBridgeHarness(makeState());
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: harness.manageMobileAccess,
    pickFolder: harness.pickFolder,
  });

  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });

  expect(screen.container.querySelector("#gemini-desktop")).not.toBeNull();
  await expect
    .element(screen.getByRole("heading", { name: "Gemini desktop connection" }))
    .toBeVisible();
  await expect.element(screen.getByText("1 of 5 checks ready")).toBeVisible();

  const radar = screen.getByRole("list", { name: "Gemini connection health checks" });
  const initialChecks = [
    [
      "Local MCP listener",
      "Off",
      "Local MCP listener is turned off. Enable it to accept Gemini connections.",
    ],
    ["Tailscale", "Ready", "Tailscale is signed in with MagicDNS and HTTPS enabled."],
    [
      "Tailscale Funnel",
      "Port in use",
      "The selected Funnel port is used by another Tailscale route. Switch ports or clear the existing route.",
    ],
    [
      "Public HTTPS",
      "Unchecked",
      "Public HTTPS endpoint has not been verified yet. Run a check to probe it.",
    ],
    [
      "Workspace access",
      "Empty",
      "No workspace is exposed to Gemini. Open a project or add a shared folder.",
    ],
  ] as const;
  for (const [index, [label, status, message]] of initialChecks.entries()) {
    const item = radar.getByRole("listitem").nth(index);
    await expect.element(item.getByText(label, { exact: true })).toBeVisible();
    await expect.element(item.getByText(status, { exact: true })).toBeVisible();
    await expect.element(item.getByText(message)).toBeVisible();
  }

  await expect
    .element(screen.getByRole("switch", { name: "Enable Tailscale Funnel" }))
    .toBeDisabled();
  await expect
    .element(screen.getByRole("button", { name: "Generate pairing code" }))
    .toBeDisabled();
  await expect.element(screen.getByRole("button", { name: "Copy MCP URL" })).toBeDisabled();

  await screen.getByRole("combobox", { name: "Funnel HTTPS port" }).click();
  await page.getByRole("option", { name: "10000", exact: true }).click();
  await screen.getByRole("button", { name: "Auto-configure & check" }).click();

  await vi.waitFor(() => {
    expect(harness.commands).toEqual([
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "autoConfigure", port: 10000 },
    ]);
  });

  await expect.element(screen.getByText("5 of 5 checks ready")).toBeVisible();
  await expect.element(screen.getByText("https://dev-box.my-net.ts.net:10000/mcp")).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Copy MCP URL" })).toBeEnabled();
  await expect
    .element(screen.getByRole("switch", { name: "Enable local MCP listener" }))
    .toBeChecked();
  await expect
    .element(screen.getByRole("switch", { name: "Enable Tailscale Funnel" }))
    .toBeChecked();
  for (const index of [0, 1, 2, 3, 4]) {
    await expect
      .element(radar.getByRole("listitem").nth(index).getByText("Ready", { exact: true }))
      .toBeVisible();
  }
});

it("shows local readiness after closing Funnel and keeps the public checks neutral", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      funnelEnabled: true,
      dnsName: "dev-box.my-net.ts.net",
      checks: makeReadyChecks(),
    }),
  );
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  const toggle = screen.getByRole("switch", { name: "Enable Tailscale Funnel" });
  await expect.element(toggle).toBeChecked();
  await toggle.click();
  await expect.element(screen.getByText("Local MCP is ready")).toBeVisible();
  await expect.element(screen.getByText("http://127.0.0.1:3774/mcp")).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Copy MCP URL" })).toBeDisabled();
  const radar = screen.getByRole("list", { name: "Gemini connection health checks" });
  for (const index of [2, 3]) {
    const badge = radar.getByRole("listitem").nth(index).getByText("Off", { exact: true });
    await expect.element(badge).toHaveClass("bg-subcard");
  }
  await toggle.click();
  await expect.element(screen.getByText("5 of 5 checks ready")).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "Copy MCP URL" })).toBeEnabled();
});

it("reports local readiness without inferring a closed route from missing ownership", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      checks: makeChecks({
        listener: "ready",
        workspace: "ready",
        tailscale: "offline",
        funnel: "unchecked",
      }),
    }),
  );
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  await expect.element(screen.getByText("Local MCP is ready")).toBeVisible();
  const radar = screen.getByRole("list", { name: "Gemini connection health checks" });
  await expect.element(radar.getByText("Offline", { exact: true })).toHaveClass("bg-subcard");
  await expect.element(radar.getByRole("listitem").nth(2).getByText("Unchecked")).toBeVisible();
  await expect.element(radar.getByText("Off", { exact: true })).not.toBeInTheDocument();
});

it("keeps a managed but unverified route switchable without advertising a public URL", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      funnelEnabled: true,
      dnsName: "dev-box.my-net.ts.net",
      checks: makeChecks({ listener: "ready", workspace: "ready", funnel: "unchecked" }),
    }),
  );
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  await expect
    .element(screen.getByRole("switch", { name: "Enable Tailscale Funnel" }))
    .toBeChecked();
  await expect.element(screen.getByRole("button", { name: "Copy MCP URL" })).toBeDisabled();
  await expect.element(screen.getByText("Local MCP is ready")).not.toBeInTheDocument();
  await expect
    .element(screen.getByText("https://dev-box.my-net.ts.net:8443/mcp"))
    .not.toBeInTheDocument();
});

it("switches to folder allowlist mode and adds and removes whitelisted folders", async () => {
  const folderPath = "F:\\Workspaces\\Alpha";
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      checks: makeChecks({ listener: "ready", workspace: "empty" }),
    }),
    [folderPath],
  );
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: harness.manageMobileAccess,
    pickFolder: harness.pickFolder,
  });

  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });

  const modeSelect = screen.getByRole("combobox", { name: "Authorized workspaces" });
  await expect.element(modeSelect).toBeVisible();
  await modeSelect.click();
  await page.getByRole("option", { name: "Projects and selected folders" }).click();
  await expect.element(screen.getByText("No additional folders selected.")).toBeVisible();

  await screen.getByRole("button", { name: "Add folder" }).click();
  await expect.element(screen.getByText(folderPath)).toBeVisible();
  await expect.element(screen.getByText("No additional folders selected.")).not.toBeInTheDocument();

  const radar = screen.getByRole("list", { name: "Gemini connection health checks" });
  await expect
    .element(radar.getByRole("listitem").nth(4).getByText("Ready", { exact: true }))
    .toBeVisible();

  await screen.getByRole("button", { name: "Remove", exact: true }).click();
  await expect.element(screen.getByText(folderPath)).not.toBeInTheDocument();
  await expect.element(screen.getByText("No additional folders selected.")).toBeVisible();
  await vi.waitFor(() => {
    expect(harness.pickFolder).toHaveBeenCalledOnce();
    expect(harness.commands).toEqual([
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "setWorkspaceMode", mode: "folders" },
      { target: "geminiMcp", action: "addFolder", path: folderPath },
      { target: "geminiMcp", action: "removeFolder", path: folderPath },
    ]);
  });
});

it("generates, reveals, copies a pairing code and public URL, and revokes authorized clients", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      funnelEnabled: true,
      funnelPort: 8443,
      dnsName: "dev-box.my-net.ts.net",
      checks: makeReadyChecks(),
      clients: [
        {
          id: "grant-1",
          name: "Gemini Web",
          level: "approval-required",
          expiresAtMs: FAR_FUTURE_EXPIRES_MS,
        },
      ],
    }),
  );
  const openExternal = vi.fn(async (_url: string) => true);
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: harness.manageMobileAccess,
    pickFolder: harness.pickFolder,
    openExternal,
  });
  using writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);

  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });

  await expect.element(screen.getByText("https://dev-box.my-net.ts.net:8443/mcp")).toBeVisible();
  await expect.element(screen.getByText("Gemini Web")).toBeVisible();

  await screen.getByRole("button", { name: "Open Gemini connector settings" }).click();
  expect(openExternal).toHaveBeenCalledWith("https://gemini.google.com/customize/connectors");
  await screen.getByRole("button", { name: "Copy MCP URL" }).click();
  await vi.waitFor(() => {
    expect(writeText).toHaveBeenCalledWith("https://dev-box.my-net.ts.net:8443/mcp");
  });

  await screen.getByRole("combobox", { name: "Pairing permission level" }).click();
  await page.getByRole("option", { name: "Auto-accept edits" }).click();
  await screen.getByRole("button", { name: "Generate pairing code" }).click();

  const pairingEl = screen.container.querySelector("#gemini-pairing");
  expect(pairingEl).not.toBeNull();
  if (!pairingEl) return;
  const pairingSection = page.elementLocator(pairingEl);

  await expect.element(pairingSection.getByText("•".repeat(15))).toBeVisible();
  await expect.element(pairingSection.getByText("EDITS-PAIR-4242")).not.toBeInTheDocument();

  await pairingSection.getByRole("button", { name: "Show code" }).click();
  await expect.element(pairingSection.getByText("EDITS-PAIR-4242")).toBeVisible();
  await expect
    .element(pairingSection.getByRole("button", { name: "Hide code" }))
    .toHaveAttribute("aria-pressed", "true");

  await pairingSection.getByRole("button", { name: "Copy pairing code" }).click();
  await vi.waitFor(() => {
    expect(writeText).toHaveBeenCalledWith("EDITS-PAIR-4242");
  });
  await expect
    .element(pairingSection.getByRole("button", { name: "Copied", exact: true }))
    .toBeVisible();

  await screen.getByRole("button", { name: "Revoke all access" }).click();
  await expect.element(screen.getByText("No authorized Gemini clients.")).toBeVisible();
  await expect.element(pairingSection.getByText("EDITS-PAIR-4242")).not.toBeInTheDocument();
  await vi.waitFor(() => {
    expect(harness.commands).toEqual([
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "pair", level: "auto-accept-edits" },
      { target: "geminiMcp", action: "revokeAll" },
    ]);
  });
});

it("stops the visible countdown when the pairing code expires", async () => {
  using _timers = fakeTimers({ now: FIXED_LOG_BASE_MS });
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      checks: makeReadyChecks(),
      pairing: { code: "ONE-TIME", level: "read-only", expiresAtMs: FIXED_LOG_BASE_MS + 2000 },
    }),
  );
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  await act(() => vi.advanceTimersByTimeAsync(1000));
  expect(screen.container.textContent).toContain("Expires in 00:01");
  expect(vi.getTimerCount()).toBeGreaterThan(0);
  await act(() => vi.advanceTimersByTimeAsync(2000));
  expect(screen.container.textContent).toContain("Pairing code expired.");
  expect(vi.getTimerCount()).toBe(0);
});

it("revokes the selected grant and preserves the other client and the pairing code", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      checks: makeReadyChecks(),
      clients: [
        { id: "grant-1", name: "Alpha", level: "read-only", expiresAtMs: FAR_FUTURE_EXPIRES_MS },
        { id: "grant-2", name: "Beta", level: "auto", expiresAtMs: FAR_FUTURE_EXPIRES_MS },
      ],
      pairing: { code: "UNUSED-CODE", level: "read-only", expiresAtMs: FAR_FUTURE_EXPIRES_MS },
    }),
  );
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  await expect.element(screen.getByText("Beta")).toBeVisible();
  await screen.getByRole("button", { name: "Revoke Beta" }).click();
  await expect.element(screen.getByText("Beta")).not.toBeInTheDocument();
  await expect.element(screen.getByRole("button", { name: "Revoke Alpha" })).toBeEnabled();
  await screen.getByRole("button", { name: "Show code" }).click();
  await expect.element(screen.getByText("UNUSED-CODE")).toBeVisible();
  expect(harness.commands).toEqual([
    { target: "geminiMcp", action: "status" },
    { target: "geminiMcp", action: "revokeClient", clientId: "grant-2" },
  ]);
});

it("refreshes grants and reports an error if session cleanup fails after revocation", async () => {
  const harness = createBridgeHarness(
    makeState({
      clients: [
        { id: "grant-1", name: "Alpha", level: "auto", expiresAtMs: FAR_FUTURE_EXPIRES_MS },
      ],
    }),
  );
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: async (input: GeminiMcpAccessCommand) => {
      const snapshot = await harness.manageMobileAccess(input);
      if (input.action === "revokeClient") throw new Error("Session cleanup failed");
      return snapshot;
    },
  });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  await screen.getByRole("button", { name: "Revoke Alpha" }).click();
  await expect.element(screen.getByRole("alert")).toBeVisible();
  await expect.element(screen.getByText("No authorized Gemini clients.")).toBeVisible();
  expect(harness.commands).toEqual([
    { target: "geminiMcp", action: "status" },
    { target: "geminiMcp", action: "revokeClient", clientId: "grant-1" },
    { target: "geminiMcp", action: "status" },
  ]);
});

it("renders 10 redacted tool call logs, refreshes, and clears them", async () => {
  const harness = createBridgeHarness(
    makeState({
      listenerEnabled: true,
      checks: makeReadyChecks(),
      logs: makeLogEntries(),
    }),
  );
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: harness.manageMobileAccess,
    pickFolder: harness.pickFolder,
  });

  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });

  const logsEl = screen.container.querySelector("#gemini-logs");
  expect(logsEl).not.toBeNull();
  if (!logsEl) return;
  const logsSection = page.elementLocator(logsEl);

  await expect.element(logsSection.getByText("10", { exact: true })).toBeVisible();
  await vi.waitFor(() => {
    expect(logsSection.getByRole("listitem").elements()).toHaveLength(10);
  });

  const newest = logsSection.getByRole("listitem").nth(0);
  await expect.element(newest.getByText("coop_read_workspace")).toBeVisible();
  await expect.element(newest.getByText("OK", { exact: true })).toBeVisible();
  await expect.element(newest.getByText("120 ms")).toBeVisible();
  await expect.element(newest.getByText("2.0 KB")).toBeVisible();
  await expect.element(newest.getByText("Truncated", { exact: true })).toBeVisible();
  await expect.element(newest.getByText("Read file")).toBeVisible();
  await expect
    .element(logsSection.getByRole("listitem").nth(1).getByText("Denied", { exact: true }))
    .toBeVisible();
  await expect
    .element(logsSection.getByRole("listitem").nth(2).getByText("Invalid", { exact: true }))
    .toBeVisible();
  await expect
    .element(logsSection.getByRole("listitem").nth(3).getByText("Error", { exact: true }))
    .toBeVisible();

  await logsSection.getByRole("button", { name: "Refresh" }).click();
  await vi.waitFor(() => {
    expect(harness.commands).toEqual([
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "status" },
    ]);
  });
  const clearButton = screen.getByRole("button", { name: "Clear logs" });
  await expect.element(clearButton).toBeEnabled();
  await clearButton.click();

  await expect.element(screen.getByText("No Gemini tool calls recorded yet.")).toBeVisible();
  await expect.element(clearButton).toBeDisabled();
  await vi.waitFor(() => {
    expect(logsEl.querySelectorAll("li")).toHaveLength(0);
    expect(harness.commands).toEqual([
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "status" },
      { target: "geminiMcp", action: "clearLogs" },
    ]);
  });
});

it("shows the desktop-only fallback when desktopBridge is unavailable", async () => {
  using _bridge = stubGlobal("desktopBridge", undefined);

  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });

  await expect
    .element(
      screen.getByText("Manage Gemini desktop connection on the computer running Co-op Code."),
    )
    .toBeVisible();
});

it("can close a public route after its local listener has stopped", async () => {
  const harness = createBridgeHarness(makeState({ listenerEnabled: false, funnelEnabled: true }));
  using _bridge = stubGlobal("desktopBridge", { manageMobileAccess: harness.manageMobileAccess });
  await using screen = await render(<GeminiDesktopSettingsPage />, {
    router: "/settings/gemini-desktop",
  });
  const toggle = screen.getByRole("switch", { name: "Enable Tailscale Funnel" });
  await expect.element(toggle).toBeChecked();
  await toggle.click();
  await expect.element(toggle).not.toBeChecked();
  await expect.element(toggle).toBeDisabled();
  expect(harness.commands.at(-1)).toEqual({
    target: "geminiMcp",
    action: "setFunnel",
    port: 8443,
    enabled: false,
  });
});
