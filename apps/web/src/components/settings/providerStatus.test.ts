import { ProviderDriverKind, ProviderInstanceId, type ServerProvider } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import {
  formatElapsedSeconds,
  getProviderSummary,
  getProviderVersionAdvisoryPresentation,
  getProviderStatusKey,
} from "./providerStatus";

const provider: ServerProvider = {
  instanceId: ProviderInstanceId.make("codex"),
  driver: ProviderDriverKind.make("codex"),
  enabled: true,
  installed: true,
  version: "1.0.0",
  status: "ready",
  auth: { status: "authenticated", label: "ChatGPT" },
  checkedAt: "2026-08-23T00:00:00.000Z",
  models: [],
  slashCommands: [],
  skills: [],
};

describe("getProviderSummary", () => {
  it("does not hide a provider error behind a previous authenticated state", () => {
    expect(
      getProviderSummary({
        ...provider,
        status: "error",
        message: "The provider process failed to start.",
      }),
    ).toEqual({
      headline: "Unavailable",
      detail: "The provider process failed to start.",
    });
  });

  it("keeps authentication failures actionable when their provider status is error", () => {
    expect(
      getProviderSummary({
        ...provider,
        status: "error",
        auth: { status: "unauthenticated" },
        message: "Run codex login.",
      }),
    ).toEqual({
      headline: "Not authenticated",
      detail: "Run codex login.",
    });
  });
});

describe("Antigravity with unchecked sign-in", () => {
  const unchecked: ServerProvider = {
    ...provider,
    instanceId: ProviderInstanceId.make("antigravity"),
    driver: ProviderDriverKind.make("antigravity"),
    status: "warning",
    auth: { status: "unknown" },
    message: "Antigravity is installed. Google account access is not checked yet.",
  };

  it("presents an unchecked Google sign-in neutrally without claiming authentication is required", () => {
    for (const auth of [unchecked.auth, { status: "unknown", type: "oauth-personal" }] as const) {
      const candidate = { ...unchecked, auth };
      expect.soft(getProviderSummary(candidate)).toEqual({
        headline: "Installed · Sign-in not checked",
        detail: unchecked.message,
      });
      expect(getProviderStatusKey(candidate)).toBe("neutral");
    }
  });

  // regression: #18623 neutral unchecked-sign-in display must not mask real warnings
  it("preserves actionable warnings, failures and disabled states outside unchecked Google sign-in", () => {
    const cases = [
      {
        name: "confirmed sign-out",
        change: { auth: { status: "unauthenticated" } },
        headline: "Not authenticated",
        status: "warning",
      },
      {
        name: "warning despite known authentication",
        change: { auth: { status: "authenticated" } },
        headline: "Needs attention",
        status: "warning",
      },
      {
        name: "probe failure",
        change: { status: "error" },
        headline: "Unavailable",
        status: "error",
      },
      {
        name: "missing CLI",
        change: { installed: false },
        headline: "Not found",
        status: "warning",
      },
      {
        name: "API key authentication",
        change: { auth: { status: "unknown", type: "gemini-api-key" } },
        headline: "Needs attention",
        status: "warning",
      },
      {
        name: "Agent Platform authentication",
        change: { auth: { status: "unknown", type: "agent-platform" } },
        headline: "Needs attention",
        status: "warning",
      },
      {
        name: "another provider",
        change: { driver: provider.driver },
        headline: "Needs attention",
        status: "warning",
      },
      {
        name: "disabled provider",
        change: { enabled: false },
        headline: "Disabled",
        status: "disabled",
      },
    ] as const;
    for (const { name, change, headline, status } of cases) {
      const candidate = { ...unchecked, ...change };
      expect.soft(getProviderSummary(candidate).headline, name).toBe(headline);
      expect.soft(getProviderStatusKey(candidate), name).toBe(status);
    }
  });
});

describe("ACP installState presentation", () => {
  const acpBase: ServerProvider = {
    ...provider,
    instanceId: ProviderInstanceId.make("acp_kimi"),
    driver: ProviderDriverKind.make("acpRegistry"),
    installed: false,
    version: null,
    status: "warning",
    auth: { status: "unknown" },
  };

  it("maps installing, timeout, install failure, auth failure, probe failure, ready, and disabled states", () => {
    const installing: ServerProvider = {
      ...acpBase,
      installState: { phase: "installing", startedAt: "2026-08-23T00:00:00.000Z" },
    };
    expect(getProviderStatusKey(installing)).toBe("neutral");
    expect(getProviderSummary(installing)).toEqual({
      headline: "Installing dependencies for the first time…",
      detail: "First-time dependency installation may take 1–3 minutes.",
    });

    const timedOut: ServerProvider = {
      ...acpBase,
      status: "error",
      installState: {
        phase: "install_timeout",
        message: "npx timed out after 180s.",
        diagnostic: "npm error network timeout",
      },
    };
    expect(getProviderStatusKey(timedOut)).toBe("error");
    expect(getProviderSummary(timedOut)).toEqual({
      headline: "Dependency installation timed out",
      detail: "npx timed out after 180s.",
    });

    const failed: ServerProvider = {
      ...acpBase,
      status: "error",
      message: "Fallback failure message.",
      installState: { phase: "install_failed" },
    };
    expect(getProviderStatusKey(failed)).toBe("error");
    expect(getProviderSummary(failed)).toEqual({
      headline: "Dependency installation failed",
      detail: "Fallback failure message.",
    });

    const authFailedDefault: ServerProvider = {
      ...acpBase,
      installed: true,
      installState: { phase: "auth_failed" },
    };
    expect(getProviderStatusKey(authFailedDefault)).toBe("warning");
    expect(getProviderSummary(authFailedDefault)).toEqual({
      headline: "Authentication or configuration error",
      detail: "Check your API key, environment variables, or launch arguments.",
    });

    const probeFailed: ServerProvider = {
      ...acpBase,
      installed: true,
      installState: { phase: "probe_failed", message: "Handshake closed unexpectedly." },
    };
    expect(getProviderStatusKey(probeFailed)).toBe("warning");
    expect(getProviderSummary(probeFailed)).toEqual({
      headline: "Agent probe failed",
      detail: "Handshake closed unexpectedly.",
    });

    const ready: ServerProvider = {
      ...acpBase,
      installed: true,
      status: "ready",
      auth: { status: "authenticated", label: "API key" },
      installState: { phase: "ready" },
    };
    expect(getProviderStatusKey(ready)).toBe("ready");
    expect(getProviderSummary(ready)).toEqual({
      headline: "Authenticated · API key",
      detail: null,
    });

    const disabled: ServerProvider = { ...timedOut, enabled: false };
    expect(getProviderStatusKey(disabled)).toBe("disabled");
    expect(getProviderSummary(disabled).headline).toBe("Disabled");
  });
});

describe("formatElapsedSeconds", () => {
  it("formats elapsed durations cleanly and ignores invalid timestamps", () => {
    const start = "2026-08-23T00:00:00.000Z";
    const startMs = Date.parse(start);
    expect(formatElapsedSeconds(null, startMs)).toBeNull();
    expect(formatElapsedSeconds(undefined, startMs)).toBeNull();
    expect(formatElapsedSeconds("not-a-date", startMs)).toBeNull();
    expect(formatElapsedSeconds(start, startMs - 5_000)).toBe("0s");
    expect(formatElapsedSeconds(start, startMs + 12_400)).toBe("12s");
    expect(formatElapsedSeconds(start, startMs + 65_000)).toBe("1m 05s");
    expect(formatElapsedSeconds(start, startMs + 120_000)).toBe("2m 00s");
  });
});

it("does not suggest copying a command that installs an incompatible latest version", () => {
  const advisory = {
    status: "behind_latest" as const,
    currentVersion: "1.0.0",
    latestVersion: "2.0.0",
    updateCommand: "npm install -g fixture@latest",
    canUpdate: true,
    checkedAt: provider.checkedAt,
    message: null,
  };
  const compatibility = {
    status: "supported" as const,
    latestVersionStatus: "broken" as const,
    message: null,
    recommendedRange: null,
    recommendedVersion: null,
  };
  expect(getProviderVersionAdvisoryPresentation(advisory, compatibility)).toBeNull();
  expect(
    getProviderVersionAdvisoryPresentation(advisory, { ...compatibility, status: "broken" }, false),
  ).toBeNull();
  expect(
    getProviderVersionAdvisoryPresentation(advisory, {
      ...compatibility,
      latestVersionStatus: "supported",
    }),
  ).not.toBeNull();
});

it("does not offer an update that cannot change a limited-support version", () => {
  // OpenCode 1.18.35 is the newest `opencode-ai`; the recommended 2.x ships as another package.
  const advisory = {
    status: "current" as const,
    currentVersion: "1.18.35",
    latestVersion: "1.18.35",
    updateCommand: "npm install -g opencode-ai@latest",
    canUpdate: true,
    checkedAt: provider.checkedAt,
    message: null,
  };
  const compatibility = {
    status: "graceful" as const,
    latestVersionStatus: "graceful" as const,
    message: null,
    recommendedRange: ">=2.0.18",
    recommendedVersion: null,
  };
  expect(getProviderVersionAdvisoryPresentation(advisory, compatibility)).toEqual({
    title: "Limited support",
    detail: "Use >=2.0.18 for full support.",
    updateCommand: null,
    emphasis: "normal",
    targetVersion: null,
  });
  expect(
    getProviderVersionAdvisoryPresentation(
      { ...advisory, status: "behind_latest", currentVersion: "1.18.34" },
      compatibility,
    )?.updateCommand,
  ).toBe(advisory.updateCommand);
});

it("shows compatibility in the version popover even when the installed version is current", () => {
  const advisory = {
    status: "current" as const,
    currentVersion: "2.0.0",
    latestVersion: "2.0.0",
    updateCommand: "npm install -g fixture@latest",
    canUpdate: true,
    checkedAt: provider.checkedAt,
    message: null,
  };
  const compatibility = {
    status: "broken" as const,
    latestVersionStatus: "broken" as const,
    message: "This version drops turns. Use 1.9.0.",
    recommendedRange: null,
    recommendedVersion: "1.9.0",
  };
  expect(getProviderVersionAdvisoryPresentation(advisory, compatibility)).toEqual({
    title: "Known broken version",
    detail: compatibility.message,
    updateCommand: null,
    emphasis: "strong",
    targetVersion: "1.9.0",
  });
  expect(
    getProviderVersionAdvisoryPresentation(undefined, {
      ...compatibility,
      status: "graceful",
      recommendedVersion: null,
      recommendedRange: ">=2.1.0",
      message: null,
    }),
  ).toEqual({
    title: "Limited support",
    detail: "Use >=2.1.0 for full support.",
    updateCommand: null,
    emphasis: "normal",
    targetVersion: null,
  });
});
