import type { AgentSessionSource } from "@coop-code/contracts";

export const IMPORT_SOURCE_NAMES: Record<AgentSessionSource, string> = {
  claudeAgent: "Claude Code CLI",
  codex: "Codex",
  pi: "Pi",
  gemini: "Gemini CLI",
};
