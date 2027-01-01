import { afterEach, beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { readPrimaryEnvironmentTarget, resolvePrimaryEnvironmentHttpUrl } from ".";
import { isMobileAccessView } from "./target";

function installTestBrowser(url: string) {
  vi.stubGlobal("window", {
    location: new URL(url),
    history: {
      replaceState: vi.fn(),
    },
  });
}

describe("environmentBootstrap", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
    installTestBrowser("http://localhost/");
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("uses the phone browser's private HTTPS origin for HTTP and WebSocket", () => {
    installTestBrowser("https://computer.example.ts.net/pair");
    expect(resolvePrimaryEnvironmentHttpUrl("/.well-known/coop/environment")).toBe(
      "https://computer.example.ts.net/.well-known/coop/environment",
    );
    expect(readPrimaryEnvironmentTarget()?.target).toEqual({
      httpBaseUrl: "https://computer.example.ts.net/",
      wsBaseUrl: "wss://computer.example.ts.net/",
    });
  });

  it("keeps phone UI during reconnect and when a disabled host returns an anonymous session", () => {
    installTestBrowser("https://computer.example.ts.net/");
    expect(isMobileAccessView({ authenticated: true, mobileAccess: true })).toBe(true);
    expect(isMobileAccessView(null)).toBe(true);
    expect(isMobileAccessView({ authenticated: false, mobileAccess: false })).toBe(true);
    expect(isMobileAccessView({ authenticated: true, mobileAccess: false })).toBe(false);
    installTestBrowser("http://127.0.0.1/");
    expect(isMobileAccessView({ authenticated: true, mobileAccess: false })).toBe(false);
    expect(isMobileAccessView(null)).toBe(false);
  });

  it.each([
    "http://192.168.1.2/",
    "https://remote.example.com/",
    "http://computer.example.ts.net/",
    "https://computer.example.ts.net:8443/",
  ])("keeps the primary environment disabled on %s", (url) => {
    installTestBrowser(url);
    expect(readPrimaryEnvironmentTarget()).toBeNull();
  });

  it("uses the vite proxy for desktop-managed loopback descriptor requests during local dev", () => {
    vi.stubEnv("VITE_DEV_SERVER_URL", "http://127.0.0.1:5733");
    vi.stubGlobal("window", {
      location: new URL("http://127.0.0.1:5733/"),
      history: {
        replaceState: vi.fn(),
      },
      desktopBridge: {
        getLocalEnvironmentEnabled: () => true,
        getLocalEnvironmentBootstraps: () => [
          {
            id: "primary",
            label: "Windows",
            httpBaseUrl: "http://127.0.0.1:3773",
            wsBaseUrl: "ws://127.0.0.1:3773",
            bootstrapToken: "desktop-bootstrap-token",
          },
        ],
      },
    });

    expect(resolvePrimaryEnvironmentHttpUrl("/.well-known/coop/environment")).toBe(
      "http://127.0.0.1:5733/.well-known/coop/environment",
    );
  });
});
