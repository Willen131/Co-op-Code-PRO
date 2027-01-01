import type { GeminiMcpAccessState, GeminiMcpHealthChecks } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  checkMessage,
  checkTone,
  countdown,
  formatBytes,
  formatDuration,
  healthSummary,
  isLocalMcpReady,
  mcpUrls,
} from "./geminiDesktopSettings.logic";

type CheckKey = keyof GeminiMcpHealthChecks;
type CheckStatus = GeminiMcpHealthChecks["listener"];

const ALL_KEYS: ReadonlyArray<CheckKey> = ["listener", "tailscale", "funnel", "https", "workspace"];

const ALL_STATUSES: ReadonlyArray<CheckStatus> = [
  "unchecked",
  "ready",
  "disabled",
  "notInstalled",
  "offline",
  "magicDns",
  "https",
  "portInUse",
  "failed",
  "empty",
];

function makeChecks(overrides: Partial<GeminiMcpHealthChecks> = {}): GeminiMcpHealthChecks {
  return {
    listener: "unchecked",
    tailscale: "unchecked",
    funnel: "unchecked",
    https: "unchecked",
    workspace: "unchecked",
    ...overrides,
  };
}

function makeState(overrides: Partial<GeminiMcpAccessState> = {}): GeminiMcpAccessState {
  return {
    target: "geminiMcp",
    listenerEnabled: true,
    localPort: 3774,
    funnelEnabled: true,
    funnelPort: 8443,
    autoCloseFunnel: true,
    dnsName: "dev-1.my-net.ts.net",
    checks: makeChecks({ listener: "ready", funnel: "ready", https: "ready" }),
    workspaceMode: "projects",
    folders: [],
    clients: [],
    logs: [],
    ...overrides,
  };
}

describe("healthSummary", () => {
  it("counts ready checks out of the five health dimensions", () => {
    expect(healthSummary(makeChecks())).toEqual({ ready: 0, total: 5 });
    expect(
      healthSummary(
        makeChecks({
          listener: "ready",
          tailscale: "ready",
          funnel: "portInUse",
          https: "disabled",
          workspace: "ready",
        }),
      ),
    ).toEqual({ ready: 3, total: 5 });
    expect(
      healthSummary(
        makeChecks({
          listener: "ready",
          tailscale: "ready",
          funnel: "ready",
          https: "ready",
          workspace: "ready",
        }),
      ),
    ).toEqual({ ready: 5, total: 5 });
  });
});

describe("isLocalMcpReady", () => {
  it("reports local readiness without assuming that an unchecked Funnel is off", () => {
    const local = makeState({
      funnelEnabled: false,
      checks: makeChecks({ listener: "ready", workspace: "ready", tailscale: "offline" }),
    });
    expect(isLocalMcpReady(local)).toBe(true);
    expect(isLocalMcpReady({ ...local, listenerEnabled: false })).toBe(false);
    expect(isLocalMcpReady({ ...local, funnelEnabled: true })).toBe(false);
    for (const overrides of [
      { listener: "failed" },
      { workspace: "empty" },
      { funnel: "ready" },
      { funnel: "portInUse" },
      { funnel: "failed" },
      { https: "failed" },
    ] as const) {
      expect(isLocalMcpReady({ ...local, checks: { ...local.checks, ...overrides } })).toBe(false);
    }
  });
});

describe("checkTone", () => {
  it.each<[CheckStatus, "green" | "yellow" | "red"]>([
    ["ready", "green"],
    ["unchecked", "yellow"],
    ["disabled", "yellow"],
    ["empty", "yellow"],
    ["notInstalled", "red"],
    ["offline", "red"],
    ["magicDns", "red"],
    ["https", "red"],
    ["portInUse", "red"],
    ["failed", "red"],
  ])("maps %s to %s", (status, expected) => {
    expect(checkTone(status)).toBe(expected);
  });
});

describe("checkMessage", () => {
  it("returns non-empty plain English guidance for every key and status", () => {
    for (const key of ALL_KEYS) {
      for (const status of ALL_STATUSES) {
        const text = checkMessage(key, status);
        expect(text.trim().length).toBeGreaterThan(0);
        expect(text).not.toContain("\u2014");
      }
    }
  });

  it("provides specific fault reasons and remediation steps per check", () => {
    expect(checkMessage("listener", "portInUse")).toMatch(/local MCP port/i);
    expect(checkMessage("listener", "disabled")).toMatch(/Enable it/i);
    expect(checkMessage("tailscale", "notInstalled")).toMatch(/Install Tailscale/i);
    expect(checkMessage("tailscale", "magicDns")).toMatch(/MagicDNS/i);
    expect(checkMessage("tailscale", "https")).toMatch(/HTTPS Certificates/i);
    expect(checkMessage("funnel", "portInUse")).toMatch(/Funnel port/i);
    expect(checkMessage("funnel", "disabled")).toMatch(/optional/i);
    expect(checkMessage("https", "disabled")).not.toMatch(/Funnel is turned off/i);
    expect(checkMessage("https", "failed")).toMatch(/HTTPS probe failed/i);
    expect(checkMessage("workspace", "empty")).toMatch(/shared folder/i);
  });
});

describe("mcpUrls", () => {
  it("builds loopback and Tailscale Funnel HTTPS URLs for valid inputs", () => {
    expect(mcpUrls(makeState({ localPort: 4321, funnelPort: 8443 }))).toEqual({
      local: "http://127.0.0.1:4321/mcp",
      publicUrl: "https://dev-1.my-net.ts.net:8443/mcp",
    });
    expect(
      mcpUrls(
        makeState({
          localPort: 3774,
          funnelPort: 10000,
          dnsName: "PC.Tail-1.TS.NET.",
        }),
      ),
    ).toEqual({
      local: "http://127.0.0.1:3774/mcp",
      publicUrl: "https://pc.tail-1.ts.net:10000/mcp",
    });
  });

  it("does not offer a public URL from ownership or DNS alone", () => {
    for (const overrides of [
      { listener: "disabled" },
      { funnel: "disabled" },
      { funnel: "unchecked" },
      { funnel: "portInUse" },
      { https: "failed" },
    ] as const) {
      const state = makeState();
      expect(mcpUrls({ ...state, checks: { ...state.checks, ...overrides } }).publicUrl).toBeNull();
    }
  });

  it("omits publicUrl when Funnel is unmanaged or dnsName is missing or unsafe", () => {
    expect(mcpUrls(makeState({ funnelEnabled: false })).publicUrl).toBeNull();
    expect(mcpUrls(makeState({ dnsName: null })).publicUrl).toBeNull();

    const unsafeHosts = [
      "",
      "a.ts.net",
      "a.b.c.ts.net",
      "-a.b.ts.net",
      "a.b-.ts.net",
      "a..ts.net",
      "a.b.ts.net:8443",
      "https://a.b.ts.net",
      "evil.com/a.b.ts.net",
      "evil@a.b.ts.net",
      "a.b.ts.net?x=1",
      "a.b.ts.net#frag",
      " a.b.ts.net ",
      "a.b.ts.net..",
      "javascript:alert(1)",
      `${"a".repeat(64)}.b.ts.net`,
      "\u212A.tail.ts.net",
    ];
    for (const dnsName of unsafeHosts) {
      expect(mcpUrls(makeState({ dnsName })).publicUrl).toBeNull();
    }
  });

  it("falls back to default loopback port and rejects invalid Funnel ports", () => {
    for (const localPort of [0, -1, 70000, 3774.5, Number.NaN]) {
      expect(mcpUrls(makeState({ localPort })).local).toBe("http://127.0.0.1:3774/mcp");
    }
    const rawPort: number = 443;
    const invalidFunnelPort = rawPort as GeminiMcpAccessState["funnelPort"];
    expect(mcpUrls(makeState({ funnelPort: invalidFunnelPort })).publicUrl).toBeNull();
  });
});

describe("countdown", () => {
  const fixedNowMs = 1_700_000_000_000;

  it("formats deterministic remaining time without reading the wall clock", () => {
    expect(countdown(fixedNowMs - 5_000, fixedNowMs)).toBe("00:00");
    expect(countdown(fixedNowMs, fixedNowMs)).toBe("00:00");
    expect(countdown(fixedNowMs + 1, fixedNowMs)).toBe("00:01");
    expect(countdown(fixedNowMs + 999, fixedNowMs)).toBe("00:01");
    expect(countdown(fixedNowMs + 65_000, fixedNowMs)).toBe("01:05");
    expect(countdown(fixedNowMs + 300_000, fixedNowMs)).toBe("05:00");
    expect(countdown(fixedNowMs + 3_599_000, fixedNowMs)).toBe("59:59");
    expect(countdown(fixedNowMs + 3_600_000, fixedNowMs)).toBe("1:00:00");
    expect(countdown(fixedNowMs + 3_665_000, fixedNowMs)).toBe("1:01:05");
    expect(countdown(Number.NaN, fixedNowMs)).toBe("00:00");
    expect(countdown(fixedNowMs + 1_000, Number.POSITIVE_INFINITY)).toBe("00:00");
  });
});

describe("formatBytes", () => {
  it("formats byte sizes across B, KB, MB, and GB with finite non-negative guards", () => {
    expect(formatBytes(-10)).toBe("0 B");
    expect(formatBytes(Number.NaN)).toBe("0 B");
    expect(formatBytes(Number.POSITIVE_INFINITY)).toBe("0 B");
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1023)).toBe("1023 B");
    expect(formatBytes(1023.6)).toBe("1.0 KB");
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(31 * 1024)).toBe("31.0 KB");
    expect(formatBytes(100 * 1024)).toBe("100 KB");
    expect(formatBytes(1024 * 1024 - 1)).toBe("1.0 MB");
    expect(formatBytes(2.5 * 1024 * 1024)).toBe("2.5 MB");
    expect(formatBytes(1024 ** 3)).toBe("1.0 GB");
  });
});

describe("formatDuration", () => {
  it("formats durations across ms, seconds, minutes, and hours cleanly", () => {
    expect(formatDuration(-5)).toBe("0 ms");
    expect(formatDuration(Number.NaN)).toBe("0 ms");
    expect(formatDuration(Number.POSITIVE_INFINITY)).toBe("0 ms");
    expect(formatDuration(0)).toBe("0 ms");
    expect(formatDuration(42)).toBe("42 ms");
    expect(formatDuration(999)).toBe("999 ms");
    expect(formatDuration(999.6)).toBe("1.0 s");
    expect(formatDuration(1000)).toBe("1.0 s");
    expect(formatDuration(1250)).toBe("1.3 s");
    expect(formatDuration(59_949)).toBe("59.9 s");
    expect(formatDuration(59_950)).toBe("1m");
    expect(formatDuration(60_000)).toBe("1m");
    expect(formatDuration(65_000)).toBe("1m 5s");
    expect(formatDuration(3_600_000)).toBe("1h");
    expect(formatDuration(3_900_000)).toBe("1h 5m");
  });
});
