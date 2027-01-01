import { msg } from "gt-react";

import type { MessageResolver } from "~/i18n/messages";

const CODEX_LOW_EFFORT_MESSAGE = msg("Low", { $context: "reasoning level" });
const CODEX_MEDIUM_EFFORT_MESSAGE = msg("Medium", { $context: "reasoning level" });
const CODEX_HIGH_EFFORT_MESSAGE = msg("High", { $context: "reasoning level" });
const CODEX_EXTRA_HIGH_EFFORT_MESSAGE = msg("Extra High", { $context: "reasoning level" });
const CODEX_MAX_EFFORT_MESSAGE = msg("Max", { $context: "reasoning level" });
const CODEX_ULTRA_EFFORT_MESSAGE = msg("Ultra", { $context: "reasoning level" });

const CODEX_EFFORT_LEVEL_MESSAGES: Record<string, string> = {
  minimal: CODEX_LOW_EFFORT_MESSAGE,
  low: CODEX_LOW_EFFORT_MESSAGE,
  medium: CODEX_MEDIUM_EFFORT_MESSAGE,
  high: CODEX_HIGH_EFFORT_MESSAGE,
  xhigh: CODEX_EXTRA_HIGH_EFFORT_MESSAGE,
  "extra high": CODEX_EXTRA_HIGH_EFFORT_MESSAGE,
  max: CODEX_MAX_EFFORT_MESSAGE,
  ultra: CODEX_ULTRA_EFFORT_MESSAGE,
};

export function formatCodexEffortLabel(idOrLabel: string, resolve: MessageResolver): string {
  const normalized = idOrLabel.trim().toLowerCase().replace(/[_-]+/g, " ");
  const message = CODEX_EFFORT_LEVEL_MESSAGES[normalized];
  return message ? resolve(message) : idOrLabel;
}

export function isUltraReasoningEffort(idOrLabel: string | null | undefined): boolean {
  return typeof idOrLabel === "string" && idOrLabel.trim().toLowerCase() === "ultra";
}
