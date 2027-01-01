import { converter } from "culori/fn";
import { describe, expect, it, vi } from "vite-plus/test";

import "~/index.css";
// The browser runner mounts this file in a frame. Supply the host boundary
// here and exercise the real top-level check separately in themePalette.test.
vi.mock("./mobileChromeBridge", () => ({
  getTopLevelMobileChromeBridge: () => window.coopMobileChrome ?? null,
}));
import {
  applyThemePalette,
  CUSTOM_THEMES_STORAGE_KEY,
  getDefaultThemeColors,
  getStandardPaintedThemeColors,
  GROVE_THEME,
  installCustomTheme,
  invalidateCustomThemes,
  THEME_APPEARANCE_MODE_STORAGE_KEY,
  THEME_FOLLOW_SYSTEM_STORAGE_KEY,
  THEME_HALVES_STORAGE_KEY,
  themeColorToHex,
  type MobileChromeThemePayload,
} from "./themePalette";

const toRgb = converter("rgb");

function paintedChannels(variable: string, canvas: readonly number[] = [0, 0, 0]): number[] {
  const probe = document.createElement("div");
  probe.style.backgroundColor = `var(${variable})`;
  document.body.append(probe);
  try {
    const color = toRgb(getComputedStyle(probe).backgroundColor)!;
    const alpha = color.alpha ?? 1;
    return [color.r, color.g, color.b].map(
      (channel, index) => (channel * alpha + (canvas[index]! / 255) * (1 - alpha)) * 255,
    );
  } finally {
    probe.remove();
  }
}

describe("standard painted theme colors", () => {
  it("match the chip surfaces index.css paints", () => {
    const root = document.documentElement;
    try {
      for (const appearance of ["light", "dark"] as const) {
        root.classList.toggle("dark", appearance === "dark");
        const colors = getStandardPaintedThemeColors(appearance);
        const canvas = paintedChannels("--background");
        for (const [variable, role] of [
          ["--background", "canvas"],
          ["--card", "surface"],
          ["--surface-raised", "surfaceRaised"],
          ["--message-surface", "messageSurface"],
        ] as const) {
          const expected = toRgb(colors[role])!;
          const painted = paintedChannels(variable, canvas);
          [expected.r, expected.g, expected.b].forEach((channel, index) => {
            expect(Math.abs(channel * 255 - painted[index]!), `${appearance} ${role}`).toBeLessThan(
              1.5,
            );
          });
        }
      }
    } finally {
      root.classList.remove("dark");
    }
  });
});

describe("mobile chrome theme bridge in browser", () => {
  const HEX6 = /^#[0-9a-f]{6}$/;

  function decodeBridgeMessage(raw: unknown): MobileChromeThemePayload {
    expect(typeof raw).toBe("string");
    const text = raw as string;
    expect(text.startsWith("theme:")).toBe(true);
    const payload = JSON.parse(text.slice("theme:".length)) as Record<string, unknown>;
    expect(Object.keys(payload).sort()).toEqual([
      "canvas",
      "card",
      "chassis",
      "dark",
      "ink",
      "line",
      "muted",
      "primary",
    ]);
    expect(typeof payload.dark).toBe("boolean");
    for (const key of ["canvas", "chassis", "card", "primary", "ink", "muted", "line"] as const) {
      expect(payload[key]).toMatch(HEX6);
    }
    return payload as unknown as MobileChromeThemePayload;
  }

  it("posts computed #RRGGBB payloads on theme init and light/dark, built-in, and custom switches", async () => {
    const messages: unknown[] = [];
    const previousBridge = window.coopMobileChrome;
    const keysToRestore = [
      "coop:theme",
      CUSTOM_THEMES_STORAGE_KEY,
      THEME_APPEARANCE_MODE_STORAGE_KEY,
      THEME_FOLLOW_SYSTEM_STORAGE_KEY,
      THEME_HALVES_STORAGE_KEY,
    ];
    const savedStorage = new Map(
      keysToRestore.map((key) => [key, window.localStorage.getItem(key)]),
    );

    try {
      for (const key of keysToRestore) window.localStorage.removeItem(key);
      window.localStorage.setItem("coop:theme", "light");
      window.localStorage.setItem(THEME_APPEARANCE_MODE_STORAGE_KEY, "light");
      window.coopMobileChrome = {
        postMessage: (message: string) => {
          messages.push(message);
        },
      };

      vi.resetModules();
      const useThemeModule = await import("./hooks/useTheme");
      expect(messages.length).toBeGreaterThanOrEqual(1);
      const initPayload = decodeBridgeMessage(messages.at(-1));
      expect(initPayload).toEqual({
        dark: false,
        canvas: "#ffffff",
        chassis: "#f4f4f4",
        card: "#ffffff",
        primary: "#16a34a",
        ink: "#18181b",
        muted: "#71717a",
        line: "#eeeeee",
      });

      const beforeDark = messages.length;
      useThemeModule.setAppearanceMode("dark");
      expect(messages.length).toBe(beforeDark + 1);
      const darkPayload = decodeBridgeMessage(messages.at(-1));
      expect(darkPayload).toEqual({
        dark: true,
        canvas: "#1a1a1c",
        chassis: "#121213",
        card: "#212124",
        primary: "#22c55e",
        ink: "#f1f1f3",
        muted: "#85858f",
        line: "#2b2b2d",
      });

      const beforeBuiltIn = messages.length;
      applyThemePalette("grove", "light");
      expect(messages.length).toBe(beforeBuiltIn + 1);
      const grovePayload = decodeBridgeMessage(messages.at(-1));
      expect(grovePayload.dark).toBe(false);
      expect(grovePayload.canvas).toBe(themeColorToHex(GROVE_THEME.colors.canvas)?.slice(0, 7));
      expect(grovePayload.chassis).toBe(themeColorToHex(GROVE_THEME.colors.chrome)?.slice(0, 7));
      expect(grovePayload.card).toBe(themeColorToHex(GROVE_THEME.colors.surface)?.slice(0, 7));
      expect(grovePayload.primary).toBe(
        themeColorToHex(GROVE_THEME.colors.messageAction)?.slice(0, 7),
      );

      invalidateCustomThemes();
      installCustomTheme({
        id: "mobile-bridge-custom",
        label: "Mobile Bridge Custom",
        appearance: "dark",
        colors: {
          ...getDefaultThemeColors("dark"),
          canvas: "#0e141b",
          chrome: "#090d12",
          surface: "#16202a",
          messageAction: "#38bdf8",
          text: "#f8fafc",
          mutedForeground: "#94a3b8",
          border: "#334155",
        },
      });
      const beforeCustom = messages.length;
      applyThemePalette("mobile-bridge-custom", "dark");
      expect(messages.length).toBe(beforeCustom + 1);
      expect(decodeBridgeMessage(messages.at(-1))).toEqual({
        dark: true,
        canvas: "#0e141b",
        chassis: "#090d12",
        card: "#16202a",
        primary: "#38bdf8",
        ink: "#f8fafc",
        muted: "#94a3b8",
        line: "#334155",
      });
    } finally {
      if (previousBridge === undefined) {
        delete window.coopMobileChrome;
      } else {
        window.coopMobileChrome = previousBridge;
      }
      for (const [key, value] of savedStorage) {
        if (value === null) window.localStorage.removeItem(key);
        else window.localStorage.setItem(key, value);
      }
      invalidateCustomThemes();
      applyThemePalette("light", "light");
      document.documentElement.classList.remove("dark");
    }
  });
});
