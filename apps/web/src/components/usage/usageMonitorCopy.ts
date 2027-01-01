import type { UsageSnapshot } from "@coop-code/contracts";
import { msg } from "gt-react";

export const USAGE_PROVIDER_NAMES: Record<UsageSnapshot["provider"], string> = {
  deepseek: "DeepSeek",
  openrouter: "OpenRouter",
  openai: "OpenAI",
  anthropic: "Anthropic",
  "kimi-cn": msg("Kimi API (China)"),
  "kimi-global": msg("Kimi API (Global)"),
  "minimax-cn": msg("MiniMax API (China)"),
  "minimax-global": msg("MiniMax API (Global)"),
  xai: "xAI (Grok)",
  "vercel-ai-gateway": "Vercel AI Gateway",
  aimlapi: "AI/ML API",
  novita: "Novita AI",
  codex: "Codex",
  claude: "Claude Code",
  antigravity: "Antigravity",
  "minimax-plan-cn": msg("MiniMax Token Plan (China)"),
  "minimax-plan-global": msg("MiniMax Token Plan (Global)"),
  "opencode-go": "OpenCode Go",
  "glm-plan-cn": msg("Zhipu GLM Coding Plan"),
  "glm-plan-global": "Z.ai GLM Coding Plan",
};

export const USAGE_MONITOR_STATUS: Record<UsageSnapshot["status"], string> = {
  disabled: msg("Not enabled"),
  ready: msg("Refresh to query this source."),
  ok: msg("Available"),
  missingKey: msg("Save an API key in Settings."),
  missingTeam: msg("Save the xAI team ID in Settings."),
  invalidCredentials: msg("The provider rejected this key. Check its permissions."),
  rateLimited: msg("The provider limited the request. Try again later."),
  unavailable: msg("Could not read usage from this source."),
  invalidResponse: msg("The provider did not return a complete usage response."),
  unsupported: msg("No provider instance supports the selected source."),
  noLocalData: msg("The runtime has not reported recent limits."),
  noLimits: msg("No limits reported."),
};
