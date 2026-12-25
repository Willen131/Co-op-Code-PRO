import type { ThemeAppearance } from "./themePalettes.js";

export type ThemePreviewColors = Readonly<{
  canvas: string;
  accent: string;
  messageAction: string;
}>;

export const STANDARD_THEME_PREVIEW_COLORS: Readonly<Record<ThemeAppearance, ThemePreviewColors>> =
  {
    light: {
      canvas: "#ffffff",
      accent: "#16a34a",
      messageAction: "#16a34a",
    },
    dark: {
      canvas: "#1a1a1c",
      accent: "#22c55e",
      messageAction: "#22c55e",
    },
  };

export type ThemePreviewRenderSpec = Readonly<{
  baseTarget: string;
  baseWeight: number;
  accent: Readonly<{
    center: readonly [x: number, y: number];
    middleOffset: number;
    middleOpacity: number;
    endOffset: number;
  }>;
  action: Readonly<{
    center: readonly [x: number, y: number];
    startOpacity: number;
    endOffset: number;
  }>;
  scale: number;
  blurAt56Px: number;
}>;

export const THEME_PREVIEW_RENDER_SPECS: Readonly<Record<ThemeAppearance, ThemePreviewRenderSpec>> =
  {
    light: {
      baseTarget: "#f4f4f4",
      baseWeight: 0.55,
      accent: {
        center: [0.76, 0.24],
        middleOffset: 0.16,
        middleOpacity: 0.3,
        endOffset: 0.42,
      },
      action: {
        center: [0.22, 0.8],
        startOpacity: 0.14,
        endOffset: 0.34,
      },
      scale: 1.04,
      blurAt56Px: 2,
    },
    dark: {
      baseTarget: "#121213",
      baseWeight: 0.55,
      accent: {
        center: [0.76, 0.24],
        middleOffset: 0.16,
        middleOpacity: 0.32,
        endOffset: 0.44,
      },
      action: {
        center: [0.22, 0.8],
        startOpacity: 0.16,
        endOffset: 0.34,
      },
      scale: 1.04,
      blurAt56Px: 2,
    },
  };
