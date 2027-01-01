import type { ProviderEnvironmentField, ProviderIcon } from "@coop-code/provider-core/client";

export type ProviderCatalogCategory = "recommended" | "domestic" | "global";

export interface CuratedAcpPreset {
  readonly agentId: string;
  readonly defaultInstanceBaseId: string;
  readonly label: string;
  readonly subtitle: string;
  readonly categories: ReadonlyArray<ProviderCatalogCategory>;
  readonly searchKeywords: ReadonlyArray<string>;
  readonly supplemental?: boolean;
  readonly requiresPrepare?: boolean;
  readonly localCommandPlaceholder: string;
  readonly icon?: ProviderIcon;
  readonly iconUrl?: string;
  readonly environmentFields: ReadonlyArray<ProviderEnvironmentField>;
}

const REGISTRY_ICON_BASE = "https://cdn.agentclientprotocol.com/registry/v1/latest";
const cdnIcon = (id: string) => `${REGISTRY_ICON_BASE}/${id}.svg`;

const DEEPSEEK_ICON: ProviderIcon = {
  viewBox: "0 0 24 24",
  fill: { light: "#4D6BFE", dark: "#6B85FF" },
  paths: [
    {
      d: "M19.8 6.4c-1.5-1.9-3.9-3-6.6-3-4.9 0-8.8 3.6-8.8 8.2 0 1.8.6 3.5 1.7 4.9L4.2 19.8c-.3.5.2 1.1.8.9l3.9-1.1c1.3.6 2.8 1 4.3 1 4.9 0 8.8-3.7 8.8-8.3 0-1.6-.5-3.1-1.3-4.4l1.9-1.2c.5-.3.3-1-.3-1l-2.5.7Zm-5.9 3.1a1.3 1.3 0 1 1 0 2.6 1.3 1.3 0 0 1 0-2.6Zm-4.3 4.2c1.2 1.2 3.3 1.6 5.4.8.4-.2.9.2.7.6-.8 1.7-3.4 2.3-5.6 1.2-.9-.5-1.5-1.2-1.8-2-.2-.5.4-.9.8-.6h.5Z",
    },
  ],
};

const ZCODE_ICON: ProviderIcon = {
  viewBox: "0 0 24 24",
  fill: { light: "#2563EB", dark: "#60A5FA" },
  paths: [
    {
      d: "M4 4h16v3.4L10.2 17H20v3H4v-3.4L13.8 7H4V4Z",
    },
  ],
};

const HERMES_ICON: ProviderIcon = {
  viewBox: "0 0 24 24",
  fill: { light: "#D97706", dark: "#FBBF24" },
  paths: [
    {
      d: "M12 2.5a2 2 0 0 1 1.3 3.5V8l5.8-2.4c.7-.3 1.4.4 1.1 1.1l-2.1 4.5-4.8 1.5v2.4l3.5 1.2c.6.2.7 1 .2 1.4L13.3 20v1.5h-2.6V20L7 17.7c-.5-.4-.4-1.2.2-1.4l3.5-1.2v-2.4L5.9 11.2 3.8 6.7c-.3-.7.4-1.4 1.1-1.1L10.7 8V6A2 2 0 0 1 12 2.5Z",
    },
  ],
};

export const CURATED_ACP_PRESETS: ReadonlyArray<CuratedAcpPreset> = [
  {
    agentId: "deepseek-harness",
    defaultInstanceBaseId: "deepseek_harness",
    label: "DeepSeek Harness",
    subtitle: "DeepSeek official Cordis agent harness (dsh)",
    categories: ["recommended", "domestic"],
    searchKeywords: ["deepseek", "dsh", "harness", "深度求索", "v4"],
    supplemental: true,
    localCommandPlaceholder: "dsh",
    icon: DEEPSEEK_ICON,
    environmentFields: [
      {
        name: "DEEPSEEK_API_KEY",
        label: "DeepSeek API key",
        description: "Optional if already configured in your local dsh profile.",
        placeholder: "sk-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "zcode",
    defaultInstanceBaseId: "zcode",
    label: "ZCode",
    subtitle: "Z.ai / Zhipu GLM coding agent harness",
    categories: ["recommended", "domestic"],
    searchKeywords: ["zcode", "z code", "z-code", "z.ai", "zhipu", "glm", "bigmodel", "智谱"],
    supplemental: true,
    localCommandPlaceholder: "zcode-acp",
    icon: ZCODE_ICON,
    environmentFields: [
      {
        name: "ZCODE_BIN",
        label: "ZCode CLI path",
        description: "Optional path to zcode if not on PATH. Reuses your local GLM Coding Plan.",
        placeholder: "zcode",
        sensitive: false,
      },
      {
        name: "BIGMODEL_API_KEY",
        label: "BigModel API key (CN)",
        description: "Optional Zhipu BigModel API key for China Mainland endpoints.",
        placeholder: "Paste API key",
        sensitive: true,
      },
      {
        name: "ZAI_API_KEY",
        label: "Z.ai API key (Global)",
        description: "Optional Z.ai API key for international endpoints.",
        placeholder: "Paste API key",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "kimi-code",
    defaultInstanceBaseId: "kimi_code",
    label: "Kimi Code",
    subtitle: "Moonshot AI terminal coding agent",
    categories: ["recommended", "domestic"],
    searchKeywords: ["kimi", "moonshot", "月之暗面", "k2"],
    localCommandPlaceholder: "kimi",
    iconUrl: cdnIcon("kimi-code"),
    environmentFields: [
      {
        name: "KIMI_API_KEY",
        label: "Kimi API key",
        description: "Optional if already signed in via kimi login.",
        placeholder: "sk-...",
        sensitive: true,
      },
      {
        name: "MOONSHOT_API_KEY",
        label: "Moonshot API key",
        description: "Optional Moonshot platform API key.",
        placeholder: "sk-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "qwen-code",
    defaultInstanceBaseId: "qwen_code",
    label: "Qwen Code",
    subtitle: "Alibaba Qwen open-source coding agent",
    categories: ["recommended", "domestic"],
    searchKeywords: ["qwen", "alibaba", "dashscope", "bailian", "通义", "千问", "百炼"],
    localCommandPlaceholder: "qwen",
    iconUrl: cdnIcon("qwen-code"),
    environmentFields: [
      {
        name: "DASHSCOPE_API_KEY",
        label: "DashScope API key",
        description: "Optional Alibaba Bailian / DashScope API key.",
        placeholder: "sk-...",
        sensitive: true,
      },
      {
        name: "OPENAI_API_KEY",
        label: "OpenAI-compatible API key",
        description: "Optional key for custom OpenAI-compatible endpoints.",
        placeholder: "sk-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "minimax-code",
    defaultInstanceBaseId: "minimax_code",
    label: "MiniMax Code",
    subtitle: "MiniMax official coding agent CLI (mcode)",
    categories: ["recommended", "domestic"],
    searchKeywords: ["minimax", "mcode", "hailuo", "海螺"],
    localCommandPlaceholder: "mcode",
    iconUrl: cdnIcon("minimax-code"),
    environmentFields: [
      {
        name: "MINIMAX_API_KEY",
        label: "MiniMax API key",
        description: "Optional if already signed in via mcode login.",
        placeholder: "Paste API key",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "gemini",
    defaultInstanceBaseId: "gemini_cli",
    label: "Gemini CLI",
    subtitle: "Google official Gemini terminal agent",
    categories: ["recommended", "global"],
    searchKeywords: ["gemini", "google", "gemini-cli"],
    localCommandPlaceholder: "gemini",
    iconUrl: cdnIcon("gemini"),
    environmentFields: [
      {
        name: "GEMINI_API_KEY",
        label: "Gemini API key",
        description: "Optional if signing in with a Google account.",
        placeholder: "AIza...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "github-copilot-cli",
    defaultInstanceBaseId: "copilot_cli",
    label: "GitHub Copilot",
    subtitle: "GitHub Copilot coding agent CLI",
    categories: ["global"],
    searchKeywords: ["github", "copilot", "gh"],
    localCommandPlaceholder: "copilot",
    iconUrl: cdnIcon("github-copilot-cli"),
    environmentFields: [
      {
        name: "COPILOT_GITHUB_TOKEN",
        label: "GitHub token",
        description: "Optional fine-grained PAT if not signed in via GitHub.",
        placeholder: "github_pat_...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "codebuddy-code",
    defaultInstanceBaseId: "codebuddy",
    label: "CodeBuddy",
    subtitle: "Tencent Cloud intelligent coding CLI",
    categories: ["domestic"],
    searchKeywords: ["codebuddy", "tencent", "腾讯"],
    localCommandPlaceholder: "codebuddy",
    iconUrl: cdnIcon("codebuddy-code"),
    environmentFields: [
      {
        name: "CODEBUDDY_API_KEY",
        label: "CodeBuddy API key",
        description: "Optional if already signed in via CodeBuddy CLI.",
        placeholder: "Paste API key",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "hermes",
    defaultInstanceBaseId: "hermes",
    label: "Hermes Agent",
    subtitle: "Nous Research autonomous coding agent",
    categories: ["global"],
    searchKeywords: ["hermes", "nous", "hermes-agent"],
    supplemental: true,
    localCommandPlaceholder: "hermes",
    icon: HERMES_ICON,
    environmentFields: [
      {
        name: "OPENROUTER_API_KEY",
        label: "OpenRouter API key",
        description: "Optional OpenRouter key for Hermes model routing.",
        placeholder: "sk-or-...",
        sensitive: true,
      },
      {
        name: "ANTHROPIC_API_KEY",
        label: "Anthropic API key",
        description: "Optional Anthropic API key for Hermes.",
        placeholder: "sk-ant-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "goose",
    defaultInstanceBaseId: "goose",
    label: "Goose",
    subtitle: "Block open-source engineering agent",
    categories: ["global"],
    searchKeywords: ["goose", "block", "square"],
    requiresPrepare: true,
    localCommandPlaceholder: "goose",
    iconUrl: cdnIcon("goose"),
    environmentFields: [
      {
        name: "ANTHROPIC_API_KEY",
        label: "Anthropic API key",
        description: "Optional Anthropic key if not configured in Goose.",
        placeholder: "sk-ant-...",
        sensitive: true,
      },
      {
        name: "OPENAI_API_KEY",
        label: "OpenAI API key",
        description: "Optional OpenAI key if not configured in Goose.",
        placeholder: "sk-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "cline",
    defaultInstanceBaseId: "cline",
    label: "Cline",
    subtitle: "Autonomous coding agent CLI",
    categories: ["global"],
    searchKeywords: ["cline", "claude dev"],
    localCommandPlaceholder: "cline",
    iconUrl: cdnIcon("cline"),
    environmentFields: [
      {
        name: "OPENROUTER_API_KEY",
        label: "OpenRouter API key",
        description: "Optional OpenRouter key if not signed in to Cline.",
        placeholder: "sk-or-...",
        sensitive: true,
      },
    ],
  },
  {
    agentId: "factory-droid",
    defaultInstanceBaseId: "factory_droid",
    label: "Factory Droid",
    subtitle: "Factory autonomous software agent CLI",
    categories: ["global"],
    searchKeywords: ["factory", "droid"],
    localCommandPlaceholder: "droid",
    iconUrl: cdnIcon("factory-droid"),
    environmentFields: [
      {
        name: "FACTORY_API_KEY",
        label: "Factory API key",
        description: "Optional key for headless Factory Droid sessions.",
        placeholder: "fk-...",
        sensitive: true,
      },
    ],
  },
];

const PRESET_BY_AGENT_ID = new Map(CURATED_ACP_PRESETS.map((preset) => [preset.agentId, preset]));

export const CURATED_ACP_PRESET_AGENT_IDS: ReadonlySet<string> = new Set(PRESET_BY_AGENT_ID.keys());

export function getCuratedAcpPreset(
  agentId: string | null | undefined,
): CuratedAcpPreset | undefined {
  if (!agentId) return undefined;
  return PRESET_BY_AGENT_ID.get(agentId.trim());
}

const RECOMMENDED_NATIVE_DRIVERS = new Set([
  "codex",
  "claudeAgent",
  "cursor",
  "grok",
  "opencode",
  "antigravity",
  "muse",
  "pi",
]);

const NATIVE_DRIVER_KEYWORDS: Readonly<Record<string, ReadonlyArray<string>>> = {
  codex: ["openai", "gpt", "codex"],
  claudeAgent: ["anthropic", "claude", "claude code"],
  cursor: ["cursor", "composer"],
  grok: ["xai", "grok"],
  opencode: ["opencode", "sst"],
  antigravity: ["google", "gemini", "agy", "antigravity"],
  muse: ["meta", "llama", "muse"],
  pi: ["pi", "mario"],
  kiro: ["aws", "amazon", "kiro"],
  fx: ["fx"],
};

export function getNativeDriverCategories(
  driverKind: string,
): ReadonlyArray<ProviderCatalogCategory> {
  return RECOMMENDED_NATIVE_DRIVERS.has(driverKind) ? ["recommended", "global"] : ["global"];
}

export function getNativeDriverSearchKeywords(driverKind: string): ReadonlyArray<string> {
  return NATIVE_DRIVER_KEYWORDS[driverKind] ?? [];
}
