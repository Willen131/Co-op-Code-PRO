import * as Schema from "effect/Schema";
import { expect, it } from "vite-plus/test";

import { DesktopAccessCommand, DesktopAccessState } from "./mobileAccess.ts";

it("keeps Gemini commands separate from legacy phone commands", () => {
  const decode = Schema.decodeUnknownSync(DesktopAccessCommand);
  const target = "geminiMcp";
  for (const request of [
    { action: "pair" },
    { action: "pair", target, level: "full-access" },
    { action: "revokeClient", target, clientId: "client-1" },
    { action: "setFunnel", target, enabled: true, port: 8443 },
    { action: "setFunnel", target, enabled: false, port: 10000 },
    { action: "status", target },
    { action: "status" },
  ]) {
    expect(decode(request)).toEqual(request);
  }
  for (const request of [
    { action: "setFunnel", target, enabled: true, port: 443 },
    { action: "autoConfigure", target, port: 443 },
    { action: "pair", target },
    { action: "revokeAll", target: "unknown" },
    { action: "revokeClient", target, clientId: "" },
    { action: "revokeClient", target },
    { action: "revokeClient", clientId: "client-1" },
  ]) {
    expect(() => decode(request)).toThrow();
  }
});

it("bounds the Gemini history while accepting the phone state unchanged", () => {
  const decode = Schema.decodeUnknownSync(DesktopAccessState);
  const mobile = {
    enabled: false,
    autoClose: true,
    origin: null,
    status: "unchecked",
    mapped: false,
    devices: [],
  };
  expect(decode(mobile)).toEqual(mobile);
  const entry = {
    id: 1,
    timestampMs: 1,
    toolName: "coop_read_workspace",
    outcome: "ok",
    durationMs: 2,
    responseBytes: 3,
    truncated: false,
    summary: "list",
  };
  const state = {
    target: "geminiMcp",
    listenerEnabled: true,
    localPort: 3774,
    funnelEnabled: false,
    funnelPort: 8443,
    autoCloseFunnel: true,
    dnsName: null,
    checks: {
      listener: "ready",
      tailscale: "offline",
      funnel: "disabled",
      https: "unchecked",
      workspace: "empty",
    },
    workspaceMode: "projects",
    folders: [],
    clients: [],
    logs: Array.from({ length: 10 }, () => entry),
  };
  expect(decode(state)).toEqual(state);
  expect(() => decode({ ...state, logs: [...state.logs, entry] })).toThrow();
});
