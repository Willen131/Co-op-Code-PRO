import { describe, expect, it, vi } from "vite-plus/test";
import {
  EnvironmentId,
  makeProviderSettingsSchema,
  SourceControlProviderKind,
} from "@coop-code/contracts";
import { UNKNOWN_SOURCE_CONTROL_CLIENT } from "@coop-code/client-runtime/source-control-clients";
import * as Schema from "effect/Schema";
import { decodeMsg } from "gt-react";

import {
  filterAvailableSettingsSearchItems,
  getSettingsSearchTargetScope,
  getThreadAutoSettlementSearchAvailability,
  isSettingsSearchScopeAvailable,
  movedSettingsPath,
  searchSettings,
  SETTINGS_CATEGORIES,
  settingsCategoryForPath,
  SETTINGS_SEARCH_ITEMS,
  sourceControlHostSearchItems,
  sourceControlHostSettingsSearchId,
  type SettingsSearchItem,
} from "./settingsSearch";

vi.mock("~/env", async (importOriginal) => ({
  ...(await importOriginal<typeof import("~/env")>()),
  isSecretsFeatureEnabled: false,
}));

const ITEMS: ReadonlyArray<SettingsSearchItem> = [
  {
    id: "word-wrap",
    title: "Word wrap",
    to: "/settings/general",
    searchTerms: ["long lines in code previews"],
  },
  {
    id: "chat-ai-sites",
    title: "AI sites",
    to: "/settings/chat-browser",
    searchTerms: ["bookmarks presets"],
  },
  {
    id: "providers",
    title: "Providers",
    to: "/settings/providers",
    searchTerms: ["claude codex agents"],
  },
];

describe("searchSettings", () => {
  it("matches titles, sections, and remembered setting details", () => {
    expect(searchSettings("word", ITEMS).map((item) => item.id)).toEqual(["word-wrap"]);
    expect(searchSettings("browser", ITEMS).map((item) => item.id)).toEqual(["chat-ai-sites"]);
    expect(searchSettings("workspace", ITEMS)).toEqual([]);
    const zh = (message: string) => (message === "Chat browser" ? "Chat 浏览器" : message);
    expect(
      searchSettings(
        "浏览器 书签",
        ITEMS.map((item) =>
          item.id === "chat-ai-sites" ? { ...item, searchTerms: ["书签"] } : item,
        ),
        zh,
      ).map((item) => item.id),
    ).toEqual(["chat-ai-sites"]);
    expect(searchSettings("claude", ITEMS).map((item) => item.id)).toEqual(["providers"]);
    expect(searchSettings("long lines", ITEMS).map((item) => item.id)).toEqual(["word-wrap"]);
    const spanish = (message: string) => (message === "Word wrap" ? "Ajuste de línea" : message);
    expect(searchSettings("ajuste", ITEMS, spanish).map((item) => item.id)).toEqual(["word-wrap"]);
    for (const query of ["fallback", "fallback agent", "fallback model"]) {
      expect(searchSettings(query)[0]).toMatchObject({
        id: "fallback-model",
        to: "/settings/threads",
        scope: "environment-defaults",
      });
    }
    for (const query of ["subagent", "subagent completion"]) {
      expect(searchSettings(query)[0]).toMatchObject({
        id: "subagent-completion-notifications",
        to: "/settings/general",
      });
    }
    for (const query of ["delegated approval", "approval delegation", "子任务 代审"]) {
      expect(searchSettings(query)[0]).toMatchObject({
        id: "approval-delegation",
        to: "/settings/threads",
        scope: "project-defaults",
      });
    }
  });

  it("hides the Secrets page from nav and search while the secrets feature is disabled", () => {
    expect(SETTINGS_CATEGORIES.flatMap((group) => group.paths)).not.toContain("/settings/secrets");
    expect(searchSettings("1password").map((item) => item.to)).not.toContain("/settings/secrets");
  });

  it("lists API delegation in the web client", () => {
    expect(SETTINGS_CATEGORIES.flatMap((group) => group.paths)).toContain(
      "/settings/api-delegation",
    );
    expect(searchSettings("api_delegate")[0]?.to).toBe("/settings/api-delegation");
    expect(searchSettings("web_chat_ask")).toEqual([]);
  });

  it("finds the Scheduled tasks page", () => {
    expect(searchSettings("scheduled tasks")[0]).toMatchObject({
      id: "scheduled-tasks",
      to: "/settings/scheduled-tasks",
    });
  });

  it("matches normalized title substrings", () => {
    expect(searchSettings("  WORD   WRAP  ", ITEMS).map((item) => item.id)).toEqual(["word-wrap"]);
    expect(searchSettings("glass").map((item) => item.id)).toEqual(["setting-glass-opacity"]);
    expect(searchSettings("panel animations").map((item) => item.id)).toEqual(["panel-animations"]);
    expect(searchSettings("thè\u{1ab0}mes")[0]?.id).toBe("theme");
    const localeLowerCase = vi.spyOn(String.prototype, "toLocaleLowerCase").mockReturnValue("gıt");
    try {
      expect(searchSettings("GIT")[0]?.id).toBe("git-fetch-interval");
      expect(localeLowerCase).not.toHaveBeenCalled();
    } finally {
      localeLowerCase.mockRestore();
    }
    expect(searchSettings("xyzzy")).toEqual([]);
  });

  it("matches query words across fields and ranks the strongest result first", () => {
    expect(searchSettings("browser bookmarks", ITEMS).map((item) => item.id)).toEqual([
      "chat-ai-sites",
    ]);
    expect(searchSettings("remote pairing")).toEqual([]);
  });

  it("hides desktop-only settings from browser search", () => {
    expect(SETTINGS_SEARCH_ITEMS.some((item) => item.id === "quit-confirmation")).toBe(true);
    expect(searchSettings("hold to quit")).toEqual([]);
    expect(searchSettings("wsl")).toEqual([]);
    expect(searchSettings("update track")).toEqual([]);
  });

  it("hides settings whose controls are unavailable", () => {
    const available = filterAvailableSettingsSearchItems({
      hasEnvironment: false,
      hasProviderSettingsEnvironment: false,
      hasThreadAutoSettlement: false,
    });

    const gatedIds = new Set<string>([
      "follow-change-request-templates",
      "git-fetch-interval",
      "network-access",
      "publish-agent-activity",
      "provider-health-check-interval",
      "source-control-writer-model",
      "review-guide-model",
      "review-guide-instructions",
      "source-control-writing-style",
      "coop-connect",
      "hold-webhooks-while-offline",
      "tailscale-https",
      "wsl-backend",
      "auto-settle-inactive-threads",
      "auto-settle-merged-threads",
      "days-before-auto-settle",
      "linked-environments",
    ]);
    expect(available.map((item) => item.id).filter((id) => gatedIds.has(id))).toEqual([]);
  });

  it("finds the Welcome page only where a primary computer can open it", () => {
    const availability = {
      hasEnvironment: true,
      hasProviderSettingsEnvironment: true,
      hasThreadAutoSettlement: false,
    };
    const ids = (hasPrimaryEnvironment: boolean) =>
      searchSettings(
        "welcome page",
        filterAvailableSettingsSearchItems({ ...availability, hasPrimaryEnvironment }),
      ).map((item) => item.id);
    // Hosted web reaches remote computers but has no primary one to set up.
    expect(ids(false)).not.toContain("welcome-page");
    expect(ids(true)).toContain("welcome-page");
  });

  it("finds keybinding commands by label, command id, and default key", () => {
    expect(searchSettings("toggle sidebar")[0]?.id).toBe("keybinding-sidebar.toggle");
    expect(searchSettings("sidebar.toggle")[0]?.id).toBe("keybinding-sidebar.toggle");
    expect(searchSettings("mod+b")[0]?.id).toBe("keybinding-sidebar.toggle");
    expect(searchSettings("copy link")[0]).toMatchObject({
      id: "keybinding-thread.copyReference",
      to: "/settings/keybindings",
    });
  });

  it("sends commands without a default binding to the section", () => {
    expect(searchSettings("thread.stop")[0]).toMatchObject({
      id: "keybinding-thread.stop",
      targetId: "keybindings",
    });
    expect(searchSettings("sidebar.toggle")[0]?.targetId).toBeUndefined();
  });

  it("finds rows by the titles shown on their pages", () => {
    for (const [title, id] of [
      ["Automatic worktree cleanup", "storage-worktrees"],
      ["Delete settled worktrees", "storage-worktrees"],
      ["Delete old browser artifacts", "storage-artifacts"],
      ["Delete old rotated logs", "storage-artifacts"],
      ["Custom search URL", "browser-search-engine"],
      ["Native sessions", "providers"],
      ["CODEX_HOME path", "providers"],
      ["Shadow home path", "providers"],
      ["Built-in tool loading strategy", "mcp-tool-loading-mode"],
    ] as const) {
      expect(searchSettings(title)[0]?.id, title).toBe(id);
    }
  });

  it("keeps catalog result ids unique", () => {
    const ids = SETTINGS_SEARCH_ITEMS.map((item) => item.id);
    expect(new Set(ids).size).toBe(ids.length);
  });
});

describe("settings search targets", () => {
  it("omits retired offline features from settings search", () => {
    for (const id of [
      "usage-providers",
      "diagnostics",
      "telemetry-export",
      "provider-update-checks",
      "update-track",
      "linked-environments",
      "coop-connect",
    ]) {
      expect(SETTINGS_SEARCH_ITEMS.some((item) => String(item.id) === id)).toBe(false);
    }
    expect(searchSettings("check for updates").map((item) => item.id)).not.toContain("app-version");
    for (const path of ["/settings/connections", "/settings/access", "/settings/diagnostics"]) {
      expect(settingsCategoryForPath(path)).toBeUndefined();
    }
  });

  it("gives every searchable destination a category", () => {
    for (const item of SETTINGS_SEARCH_ITEMS) {
      if (item.to === "/settings/secrets") continue;
      expect(settingsCategoryForPath(item.to), item.to).toBeDefined();
    }
  });

  it("keeps environment-wide settings out of project scopes", () => {
    const fallback = getSettingsSearchTargetScope("fallback-model")!;
    expect(fallback.scope).toBe("environment-defaults");
    expect(isSettingsSearchScopeAvailable(fallback.scope, "environment")).toBe(true);
    expect(isSettingsSearchScopeAvailable(fallback.scope, "all")).toBe(true);
    expect(isSettingsSearchScopeAvailable(fallback.scope, "project")).toBe(false);
    for (const id of ["response-streaming", "speech-project-dictionary"]) {
      expect(getSettingsSearchTargetScope(id)?.scope).toBe("project-defaults");
    }
    for (const scope of ["all", "environment", "project"] as const) {
      expect(isSettingsSearchScopeAvailable("project-defaults", scope)).toBe(true);
    }
    for (const id of ["tool-call-visibility", "boring-sidebar"]) {
      expect(getSettingsSearchTargetScope(id)!.scope).toBeNull();
    }
  });
});

describe("auto-settlement search availability", () => {
  function environment(id: string, { connected = true, loaded = true } = {}) {
    return {
      environmentId: EnvironmentId.make(id),
      connection: { phase: connected ? ("connected" as const) : ("offline" as const) },
      serverConfig: loaded ? { environment: { capabilities: {} } } : null,
    };
  }

  const capable = environment("capable");
  const offline = environment("offline", { connected: false });
  const loading = environment("loading", { loaded: false });
  const environments = [capable, offline, loading];

  it("keeps results discoverable when one connected environment supports them", () => {
    const availability = getThreadAutoSettlementSearchAvailability(environments);
    expect(availability.eligibleEnvironmentIds).toEqual([capable.environmentId]);
    const items = filterAvailableSettingsSearchItems({
      hasEnvironment: true,
      hasProviderSettingsEnvironment: true,
      hasThreadAutoSettlement: availability.eligibleEnvironmentIds.length > 0,
    });
    expect(searchSettings("auto-settle", items).map((item) => item.id)).toEqual([
      "auto-settle-inactive-threads",
      "auto-settle-merged-threads",
      "days-before-auto-settle",
      "keep-threads-with-pull-requests",
    ]);
  });

  it.each([offline, loading])(
    "does not render the target on $environmentId or silently fall back",
    (selected) => {
      expect(
        getThreadAutoSettlementSearchAvailability(environments, {
          kind: "environment",
          environmentIds: [selected.environmentId],
        }),
      ).toEqual({ eligibleEnvironmentIds: [capable.environmentId], isTargetAvailable: false });
    },
  );

  it("ignores offline and unloaded targets when all connected targets support the setting", () => {
    const selected = [capable, offline, loading];
    expect(
      getThreadAutoSettlementSearchAvailability(selected, {
        kind: "all",
        environmentIds: selected.map((entry) => entry.environmentId),
      }).isTargetAvailable,
    ).toBe(true);
  });
});

describe("source control host search items", () => {
  const definition = {
    ...UNKNOWN_SOURCE_CONTROL_CLIENT,
    kind: SourceControlProviderKind.make("example"),
    label: "Example",
    searchKeywords: ["sample"],
    settings: makeProviderSettingsSchema({ apiToken: Schema.String }),
  };

  it("lists a host by its label, its keywords, and its settings fields", () => {
    const items = sourceControlHostSearchItems([UNKNOWN_SOURCE_CONTROL_CLIENT, definition]);
    expect(items.map((item) => decodeMsg(item.title))).toEqual(["Example credentials"]);
    expect(searchSettings("sample apitoken", items).map((item) => item.id)).toEqual([
      sourceControlHostSettingsSearchId("example"),
    ]);
  });

  it("lists a host with credentials by its accounts, token and CLI", () => {
    const items = sourceControlHostSearchItems([
      {
        ...definition,
        credentials: {
          cliName: "ex",
          cliLabel: "Example CLI",
          loginCommand: "ex login",
          tokenEnvVar: "EX_TOKEN",
          tokenAccess: "access",
          newTokenUrl: (host) => `https://${host}/tokens`,
        },
      },
    ]);
    expect(items.map((item) => decodeMsg(item.title))).toEqual(["Example accounts and token"]);
    expect(searchSettings("ex switch accounts", items)).toHaveLength(1);
  });

  it("finds the built-in hosts by their own words", () => {
    expect(searchSettings("codeberg").map((item) => item.id)).toContain("source-control");
    expect(searchSettings("ghes").map((item) => item.id)).toContain(
      sourceControlHostSettingsSearchId("github"),
    );
  });
});

describe("movedSettingsPath", () => {
  it("sends old links to the page their row moved to", () => {
    expect(movedSettingsPath("/settings/general", "text-generation-model")).toBe(
      "/settings/threads",
    );
    expect(movedSettingsPath("/settings/source-control", "worktree-branch-naming")).toBe(
      "/settings/worktrees",
    );
    expect(movedSettingsPath("/settings/appearance", "diff-color-scheme")).toBe("/settings/diffs");
    expect(movedSettingsPath("/settings/connections", "network-access")).toBeNull();
    expect(movedSettingsPath("/settings/storage", "storage-worktrees")).toBe("/settings/worktrees");
    expect(movedSettingsPath("/settings/storage", "")).toBe("/settings/maintenance");
    expect(movedSettingsPath("/settings/integrations", "devices")).toBe("/settings/devices");
    expect(movedSettingsPath("/settings/beta", "")).toBe("/settings/threads");
    expect(movedSettingsPath("/settings/labs", "simlock-hosts")).toBe("/settings/devices");
    expect(movedSettingsPath("/settings/labs", "worktree-fast-checkout")).toBe(
      "/settings/worktrees",
    );
    expect(movedSettingsPath("/settings/about", "cli-command")).toBe("/settings/maintenance");
    expect(movedSettingsPath("/settings/labs", "boring-sidebar")).toBe("/settings/general");
    expect(movedSettingsPath("/settings/beta", "boring-sidebar-multiline")).toBe(
      "/settings/general",
    );
    expect(movedSettingsPath("/settings/providers", "agent-presets")).toBe("/settings/presets");
    expect(movedSettingsPath("/settings/projects", "project-memories")).toBe("/settings/memories");
    expect(movedSettingsPath("/settings/presets-and-memories", "")).toBe("/settings/presets");
    expect(movedSettingsPath("/settings/presets-and-memories", "project-memories")).toBe(
      "/settings/memories",
    );
  });

  it("leaves current pages alone", () => {
    expect(movedSettingsPath("/settings/general", "time-format")).toBeNull();
    expect(movedSettingsPath("/settings/projects", "project-defaults")).toBeNull();
    expect(movedSettingsPath("/settings/providers", "providers")).toBeNull();
    expect(movedSettingsPath("/settings/presets", "agent-presets")).toBeNull();
    expect(movedSettingsPath("/settings/memories", "project-memories")).toBeNull();
    expect(movedSettingsPath("/settings/connections", "remote-environments")).toBeNull();
    expect(movedSettingsPath("/settings/appearance", "theme")).toBeNull();
    expect(movedSettingsPath("/settings/chat-browser", "chat-ai-sites")).toBeNull();
  });

  it("groups Presets & memories right below Agents & models and indexes updates & global memory", () => {
    const labels = SETTINGS_CATEGORIES.map((category) => category.label);
    const agentsIdx = labels.indexOf("Agents & models");
    expect(agentsIdx).toBeGreaterThanOrEqual(0);
    expect(labels[agentsIdx + 1]).toBe("Presets & memories");
    const presetsAndMemories = SETTINGS_CATEGORIES[agentsIdx + 1]!;
    expect(presetsAndMemories.paths).toEqual(["/settings/presets", "/settings/memories"]);
    expect(SETTINGS_CATEGORIES[agentsIdx]!.paths).not.toContain("/settings/presets");
    expect(
      SETTINGS_CATEGORIES.find((category) => category.label === "Code & workspace")?.paths,
    ).not.toContain("/settings/memories");

    expect(searchSettings("github release upgrade").map((item) => item.id)).toContain(
      "check-for-updates",
    );
    expect(searchSettings("_global.md 64kb").map((item) => item.id)).toContain("project-memories");
  });

  it("indexes text generation assignments on /settings/providers and gates it by textGeneratorsOnly", () => {
    expect(searchSettings("text generation assignments")[0]).toMatchObject({
      id: "text-generation-assignments",
      to: "/settings/providers",
    });
    expect(searchSettings("default text generation model").map((item) => item.id)).toContain(
      "text-generation-assignments",
    );
    const hidden = filterAvailableSettingsSearchItems({
      hasEnvironment: true,
      hasProviderSettingsEnvironment: true,
      hasThreadAutoSettlement: false,
      hasTextGeneratorsEnvironment: false,
    });
    expect(hidden.map((item) => item.id)).not.toContain("text-generation-assignments");
    const visible = filterAvailableSettingsSearchItems({
      hasEnvironment: true,
      hasProviderSettingsEnvironment: true,
      hasThreadAutoSettlement: false,
      hasTextGeneratorsEnvironment: true,
    });
    expect(visible.map((item) => item.id)).toContain("text-generation-assignments");
  });
});
