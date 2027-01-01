import { ProviderInstanceId, type AgentPreset } from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { expect, it } from "vite-plus/test";
import {
  outputPath,
  contextConnectors,
  contextSpace,
  deriveContextOutputGroups,
  describeThreadContextBudget,
  formatAutoCompactThresholdSourceLabel,
  resolveThreadContextBudget,
  resolveThreadPresetMaxContextTokens,
} from "./threadDetailsContext.logic";

it("splits only the usable budget into bounded used and available tokens", () => {
  expect(contextSpace(120, 900)).toEqual({ used: 120, available: 780 });
  expect(contextSpace(950, 900)).toEqual({ used: 900, available: 0 });
  for (const invalid of [-1, NaN, Infinity]) {
    expect(contextSpace(invalid, 900)).toEqual({ used: 0, available: 900 });
    expect(contextSpace(120, invalid)).toEqual({ used: 0, available: 0 });
  }
});

it("lists reported integrations once and omits other tool sources", () => {
  const integration = { kind: "integration", key: "example", name: "Example" };
  expect(
    contextConnectors([
      { item: { toolSource: integration } },
      { item: { toolSource: { kind: "browser", key: "browser", name: "Browser" } } },
      { item: { toolSource: integration } },
    ] as never),
  ).toEqual([integration]);
});
it("keeps POSIX roots, Windows drives and UNC shares", () => {
  expect(outputPath("file:///Users/me/a%20b.md")).toBe("/Users/me/a b.md");
  expect(outputPath("file:///C:/Work/a.ts#L4")).toBe("C:/Work/a.ts");
  expect(outputPath("file://host/share/a.txt")).toBe("//host/share/a.txt");
  expect(outputPath("https://example.com/a.md")).toBeNull();
  const groups = deriveContextOutputGroups({
    messages: [
      {
        role: "assistant",
        streaming: false,
        text: "[one](/a/demo.md) [two](/b/demo.md) [same](/a/demo.md)",
      },
    ],
  });
  expect(groups.referenced.map((file) => file.fullPath)).toEqual(["/a/demo.md", "/b/demo.md"]);
});

it("resolves preset context cap from thread tag first, then matching agent preset", () => {
  const presets: ReadonlyArray<AgentPreset> = [
    {
      id: "focused",
      name: "Focused",
      modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" },
      readOnly: false,
      maxContextTokens: 128_000,
      maxTurnsFallback: 15,
      instructions: "",
    },
    {
      id: "uncapped",
      name: "Uncapped",
      modelSelection: { instanceId: ProviderInstanceId.make("codex"), model: "gpt-5.4" },
      readOnly: false,
      maxContextTokens: null,
      maxTurnsFallback: 15,
      instructions: "",
    },
  ];

  expect(
    resolveThreadPresetMaxContextTokens(["coop:preset:focused", "coop:max-tokens:96000"], presets),
  ).toBe(96_000);
  expect(resolveThreadPresetMaxContextTokens(["coop:preset:focused"], presets)).toBe(128_000);
  expect(resolveThreadPresetMaxContextTokens(["coop:preset:uncapped"], presets)).toBeNull();
  expect(resolveThreadPresetMaxContextTokens(["coop:preset:missing"], presets)).toBeNull();
  expect(resolveThreadPresetMaxContextTokens(undefined, presets)).toBeNull();
});

it("computes context budget with preset cap, overflow clamping, and model window fallback", () => {
  expect(
    resolveThreadContextBudget({
      usedTokens: 49_600,
      modelMaxTokens: 1_000_000,
      presetMaxContextTokens: 128_000,
      autoCompactThreshold: 900_000,
    }),
  ).toEqual({
    effectiveMaxTokens: 128_000,
    modelMaxTokens: 1_000_000,
    presetCap: 128_000,
    usesPresetCap: true,
    effectiveCompactAt: null,
    autoCompactThresholdSource: null,
    compactBudgetTokens: 128_000,
    compactUsedPercent: 39,
    usedPercent: 39,
    availablePercent: 61,
    hasReachedCompactBudget: false,
    hasReachedAutoCompact: false,
    space: { used: 49_600, available: 78_400 },
  });

  expect(
    resolveThreadContextBudget({
      usedTokens: 150_000,
      modelMaxTokens: 1_000_000,
      presetMaxContextTokens: 128_000,
      autoCompactThreshold: 110_000,
    }),
  ).toEqual({
    effectiveMaxTokens: 128_000,
    modelMaxTokens: 1_000_000,
    presetCap: 128_000,
    usesPresetCap: true,
    effectiveCompactAt: 110_000,
    autoCompactThresholdSource: null,
    compactBudgetTokens: 110_000,
    compactUsedPercent: 100,
    usedPercent: 100,
    availablePercent: 0,
    hasReachedCompactBudget: true,
    hasReachedAutoCompact: true,
    space: { used: 110_000, available: 0 },
  });

  expect(
    resolveThreadContextBudget({
      usedTokens: 49_600,
      modelMaxTokens: 0,
      presetMaxContextTokens: 128_000,
      autoCompactThreshold: null,
    }),
  ).toEqual({
    effectiveMaxTokens: 128_000,
    modelMaxTokens: 0,
    presetCap: 128_000,
    usesPresetCap: true,
    effectiveCompactAt: null,
    autoCompactThresholdSource: null,
    compactBudgetTokens: 128_000,
    compactUsedPercent: 39,
    usedPercent: 39,
    availablePercent: 61,
    hasReachedCompactBudget: false,
    hasReachedAutoCompact: false,
    space: { used: 49_600, available: 78_400 },
  });

  expect(
    resolveThreadContextBudget({
      usedTokens: 49_600,
      modelMaxTokens: 128_000,
      presetMaxContextTokens: 256_000,
      autoCompactThreshold: 110_000,
    }),
  ).toEqual({
    effectiveMaxTokens: 128_000,
    modelMaxTokens: 128_000,
    presetCap: null,
    usesPresetCap: false,
    effectiveCompactAt: 110_000,
    autoCompactThresholdSource: null,
    compactBudgetTokens: 110_000,
    compactUsedPercent: 45,
    usedPercent: 45,
    availablePercent: 55,
    hasReachedCompactBudget: false,
    hasReachedAutoCompact: false,
    space: { used: 49_600, available: 60_400 },
  });

  expect(
    resolveThreadContextBudget({
      usedTokens: 49_600,
      modelMaxTokens: 1_000_000,
      presetMaxContextTokens: null,
      autoCompactThreshold: 900_000,
    }),
  ).toEqual({
    effectiveMaxTokens: 1_000_000,
    modelMaxTokens: 1_000_000,
    presetCap: null,
    usesPresetCap: false,
    effectiveCompactAt: 900_000,
    autoCompactThresholdSource: null,
    compactBudgetTokens: 900_000,
    compactUsedPercent: 6,
    usedPercent: 6,
    availablePercent: 94,
    hasReachedCompactBudget: false,
    hasReachedAutoCompact: false,
    space: { used: 49_600, available: 850_400 },
  });
});

it("separates physical max window from effective auto-compact budget and leaves unknown windows blank", () => {
  const antigravity = resolveThreadContextBudget({
    usedTokens: 473_000,
    modelMaxTokens: 1_048_576,
    autoCompactThreshold: 524_288,
    autoCompactThresholdSource: "observed",
  });
  expect(antigravity.effectiveMaxTokens).toBe(1_048_576);
  expect(antigravity.effectiveCompactAt).toBe(524_288);
  expect(antigravity.compactBudgetTokens).toBe(524_288);
  expect(antigravity.compactUsedPercent).toBe(90);
  expect(antigravity.usedPercent + antigravity.availablePercent).toBe(100);
  expect(antigravity.autoCompactThresholdSource).toBe("observed");

  const thresholdOnly = resolveThreadContextBudget({
    usedTokens: 42_000,
    modelMaxTokens: 0,
    autoCompactThreshold: 84_000,
    autoCompactThresholdSource: "observed",
  });
  expect(thresholdOnly).toMatchObject({
    effectiveMaxTokens: 0,
    effectiveCompactAt: 84_000,
    compactBudgetTokens: 84_000,
    usedPercent: 50,
  });
  expect(describeThreadContextBudget(thresholdOnly, 42_000, String)).toMatchObject({
    kind: "auto_compact_observed",
    caption: expect.stringContaining("84000"),
    windowLabel: null,
    summaryTooltip: expect.stringContaining("42000 / 84000 (50%)"),
  });

  const unknownWindow = resolveThreadContextBudget({
    usedTokens: 42_000,
    modelMaxTokens: 0,
    autoCompactThreshold: null,
  });
  expect(unknownWindow.effectiveMaxTokens).toBe(0);
  expect(unknownWindow.effectiveCompactAt).toBeNull();
  expect(unknownWindow.compactBudgetTokens).toBe(0);
  expect(unknownWindow.compactUsedPercent).toBe(0);
  expect(unknownWindow.availablePercent).toBe(0);
  expect(describeThreadContextBudget(unknownWindow, 42_000, String)).toMatchObject({
    kind: "none",
    pendingLimitCaption: null,
    summaryTooltip: null,
    overshootNotice: null,
  });

  expect(formatAutoCompactThresholdSourceLabel("override")).toBe("Manual override");
  expect(formatAutoCompactThresholdSourceLabel("protocol")).toBe("Protocol reported");
  expect(formatAutoCompactThresholdSourceLabel("config")).toBe("Local config");
  expect(formatAutoCompactThresholdSourceLabel("observed")).toBe("Observed calibration");
  expect(formatAutoCompactThresholdSourceLabel(null)).toBeNull();
});

it.each([
  ["observed", "observed", "earlier runs"],
  ["protocol", "provider", "provider reports"],
  ["config", "configured", "local config"],
  ["override", "custom", "custom model setting"],
  [null, "", "with auto-compaction"],
] as const)("distinguishes %s thresholds from presets and windows", (source, label, reason) => {
  for (const [modelMaxTokens, presetMaxContextTokens] of [
    [1000, null],
    [1000, 800],
    [0, 800],
  ] as const) {
    const budget = resolveThreadContextBudget({
      usedTokens: 601,
      modelMaxTokens,
      presetMaxContextTokens,
      autoCompactThreshold: 600,
      autoCompactThresholdSource: source,
    });
    const description = describeThreadContextBudget(budget, 601, String);
    expect(description.kind).toBe(`auto_compact_${source ?? "generic"}`);
    expect(description.sourceLabel).toBe(formatAutoCompactThresholdSourceLabel(source));
    expect(description.availableLabel).toBe("Available before auto-compact");
    expect(description.windowLabel).toBe(modelMaxTokens ? "Model window 1000" : null);
    const caption = [
      `Counted against ${label ? label + " " : ""}auto-compact 600`,
      presetMaxContextTokens ? "Preset cap 800" : null,
      modelMaxTokens ? "Model window 1000" : null,
    ]
      .filter(Boolean)
      .join(" · ");
    expect(description.caption).toBe(caption);
    expect(description.pendingLimitCaption).toBe(caption);
    expect(description.tooltip).toContain(reason);
    expect(description.tooltip?.includes("model window")).toBe(modelMaxTokens > 0);
    expect(description.tooltip?.includes("800")).toBe(presetMaxContextTokens !== null);
    const notice =
      source === "observed"
        ? "Reached estimated auto-compact threshold"
        : "Reached auto-compact threshold";
    expect(description.summaryTooltip).toBe(`601 / 600 (100%) · ${notice} · ${caption}`);
  }
});

it("uses actual tokens for threshold notices even when the percentage rounds to 100", () => {
  for (const usedTokens of [521_499, 521_500, 530_000]) {
    const budget = resolveThreadContextBudget({
      usedTokens,
      modelMaxTokens: 1_000_000,
      autoCompactThreshold: 521_500,
    });
    expect(budget.usedPercent).toBe(100);
    expect(budget.availablePercent).toBe(0);
    expect(budget.hasReachedAutoCompact).toBe(usedTokens >= 521_500);
    expect(budget.hasReachedCompactBudget).toBe(usedTokens >= 521_500);
    expect(budget.space.available).toBe(usedTokens < 521_500 ? 1 : 0);
  }
});

it("distinguishes model and preset limits at equality and while usage is unknown", () => {
  for (const modelMaxTokens of [0, 1000]) {
    const budget = resolveThreadContextBudget({
      usedTokens: 800,
      modelMaxTokens,
      presetMaxContextTokens: 800,
    });
    expect(describeThreadContextBudget(budget, 800, String)).toMatchObject({
      kind: "preset_cap",
      overshootNotice: "Reached preset context cap",
      caption: modelMaxTokens ? "Preset cap 800 · Model window 1000" : "Preset cap 800",
    });
  }
  for (const usedTokens of [null, undefined, NaN, -1, Infinity, 0, 999, 1000]) {
    const budget = resolveThreadContextBudget({ usedTokens, modelMaxTokens: 1000 });
    expect(budget.hasReachedAutoCompact).toBe(false);
    const description = describeThreadContextBudget(budget, usedTokens, String);
    expect(description).toMatchObject({
      kind: "model_window",
      availableLabel: "Free space",
      pendingLimitCaption: "Model window 1000",
      overshootNotice: usedTokens === 1000 ? "Reached context window limit" : null,
    });
    expect(description.summaryTooltip !== null).toBe(
      usedTokens === 0 || usedTokens === 999 || usedTokens === 1000,
    );
  }
});

it("parses expanded extensions, markdown angle/title destinations, and rejects schemes and noise segments", () => {
  expect(outputPath('<path/a b.md> "title"')).toBe("path/a b.md");
  expect(outputPath("path/a.md 'title'")).toBe("path/a.md");
  expect(outputPath("path/a.md (title)")).toBe("path/a.md");
  expect(outputPath("assets/preview.png")).toBe("assets/preview.png");
  expect(outputPath("src/App.vue")).toBe("src/App.vue");
  expect(outputPath("scripts/build.mjs")).toBe("scripts/build.mjs");
  expect(outputPath(".env.example")).toBe(".env.example");
  expect(outputPath("apps/web/.env.example")).toBe("apps/web/.env.example");
  expect(outputPath("deploy/prod.env.example")).toBe("deploy/prod.env.example");
  expect(outputPath("src/tmpDir.ts")).toBe("src/tmpDir.ts");

  expect(outputPath("mailto:test@example.com")).toBeNull();
  expect(outputPath("data:text/plain,a.md")).toBeNull();
  expect(outputPath("conversation://abc/notes.md")).toBeNull();
  expect(outputPath(".coop-code/tasks/stage0.md")).toBeNull();
  expect(outputPath(".tmp/a.md")).toBeNull();
  expect(outputPath("work/.plans/plan.md")).toBeNull();
  expect(outputPath(".gemini/brain/report.md")).toBeNull();
  expect(outputPath("node_modules/pkg/index.js")).toBeNull();
});

it("aggregates checkpoint stats in reverse recency order, handles deletion, and preserves checkpoint metadata over file_change", () => {
  const result = deriveContextOutputGroups({
    workspaceRoot: "F:\\repo\\",
    checkpoints: [
      {
        status: "ready",
        runId: "run-2",
        capturedAt: DateTime.makeUnsafe("2026-06-01T00:02:00Z"),
        ordinalWithinScope: 2,
        files: [
          { path: "src/a.ts", kind: "modified", additions: 5, deletions: 2 },
          { path: "src/old.ts", kind: "deleted", additions: 0, deletions: 10 },
        ],
      },
      {
        status: "ready",
        runId: "run-1",
        capturedAt: DateTime.makeUnsafe("2026-06-01T00:01:00Z"),
        ordinalWithinScope: 1,
        files: [
          { path: "src/a.ts", kind: "added", additions: 12, deletions: 0 },
          { path: "src/old.ts", kind: "added", additions: 10, deletions: 0 },
        ],
      },
    ],
    turnItems: [
      {
        item: {
          type: "file_change",
          runId: "run-3",
          fileName: "F:/repo/src/a.ts",
          changes: [{ path: "src/live.ts" }],
        },
      },
    ],
  });

  expect(result.changed.map((entry) => entry.displayPath)).toEqual([
    "src/live.ts",
    "src/a.ts",
    "src/old.ts",
  ]);
  const live = result.changed[0]!;
  expect(live).toMatchObject({
    source: "file_change",
    additions: null,
    deletions: null,
    kind: null,
    deleted: false,
  });
  const a = result.changed[1]!;
  expect(a).toMatchObject({
    source: "checkpoint",
    additions: 17,
    deletions: 2,
    kind: "modified",
    deleted: false,
  });
  const oldFile = result.changed[2]!;
  expect(oldFile).toMatchObject({
    source: "checkpoint",
    additions: 10,
    deletions: 10,
    kind: "deleted",
    deleted: true,
  });

  const orderPreserved = deriveContextOutputGroups({
    workspaceRoot: "/repo",
    checkpoints: [
      {
        status: "ready",
        runId: "run-1",
        capturedAt: DateTime.makeUnsafe("2026-06-01T00:01:00Z"),
        ordinalWithinScope: 1,
        files: [{ path: "src/older.ts", kind: "modified", additions: 2, deletions: 0 }],
      },
      {
        status: "ready",
        runId: "run-2",
        capturedAt: DateTime.makeUnsafe("2026-06-01T00:02:00Z"),
        ordinalWithinScope: 2,
        files: [{ path: "src/newer.ts", kind: "modified", additions: 3, deletions: 0 }],
      },
    ],
    turnItems: [
      { item: { type: "file_change", runId: "run-1", fileName: "src/older.ts" } },
      { item: { type: "file_change", runId: "run-1", fileName: "src/truncated-extra.ts" } },
    ],
  });
  expect(orderPreserved.changed.map((entry) => entry.displayPath)).toEqual([
    "src/truncated-extra.ts",
    "src/newer.ts",
    "src/older.ts",
  ]);
});

it("filters rolled_back runs and non-ready checkpoints and tracks truncated checkpoint totals", () => {
  const at = DateTime.makeUnsafe("2026-06-01T00:00:00Z");
  const result = deriveContextOutputGroups({
    workspaceRoot: "/repo",
    runs: [
      { id: "run-ok", status: "completed" },
      { id: "run-rb", status: "rolled_back" },
    ],
    checkpoints: [
      {
        status: "ready",
        runId: "run-rb",
        capturedAt: at,
        ordinalWithinScope: 1,
        files: [{ path: "src/reverted.ts", kind: "added", additions: 5, deletions: 0 }],
      },
      {
        status: "missing",
        runId: "run-ok",
        capturedAt: at,
        ordinalWithinScope: 2,
        files: [{ path: "src/missing.ts", kind: "added", additions: 1, deletions: 0 }],
      },
      {
        status: "error",
        runId: "run-ok",
        capturedAt: at,
        ordinalWithinScope: 3,
        files: [{ path: "src/errored.ts", kind: "added", additions: 1, deletions: 0 }],
      },
      {
        status: "stale",
        runId: "run-ok",
        capturedAt: at,
        ordinalWithinScope: 4,
        files: [{ path: "src/stale.ts", kind: "added", additions: 1, deletions: 0 }],
      },
      {
        status: "ready",
        runId: "run-ok",
        capturedAt: at,
        ordinalWithinScope: 5,
        files: [{ path: "src/kept.ts", kind: "modified", additions: 3, deletions: 1 }],
        filesTotal: { count: 12, additions: 40, deletions: 5 },
      },
    ],
    turnItems: [
      { item: { type: "file_change", runId: "run-rb", fileName: "src/rb-turn.ts" } },
      { item: { type: "file_change", runId: "run-ok", fileName: "src/ok-turn.ts" } },
    ],
  });

  expect(result.changed.map((entry) => entry.displayPath)).toEqual([
    "src/ok-turn.ts",
    "src/kept.ts",
  ]);
  expect(result.hasTruncatedCheckpoints).toBe(true);
  expect(result.truncatedFilesCount).toBe(11);
  expect(result.totalCount).toBe(2);
});

it("deduplicates Windows workspace paths, omits changed files from referenced, formats directory labels, and parses markdown fences", () => {
  const at = DateTime.makeUnsafe("2026-06-01T00:00:00Z");
  const result = deriveContextOutputGroups({
    workspaceRoot: "F:/repo/",
    checkpoints: [
      {
        status: "ready",
        runId: null,
        capturedAt: at,
        ordinalWithinScope: 1,
        files: [
          { path: "F:/repo/src/a.ts", kind: "modified", additions: 2, deletions: 0 },
          { path: "f:\\repo\\src\\A.ts", kind: "modified", additions: 3, deletions: 1 },
          { path: "./src/a.ts", kind: "modified", additions: 1, deletions: 0 },
          { path: "README.md", kind: "modified", additions: 1, deletions: 0 },
          {
            path: "packages/provider-acp/src/server/adapter.ts",
            kind: "modified",
            additions: 4,
            deletions: 0,
          },
          { path: "apps/web/src/index.ts", kind: "modified", additions: 2, deletions: 0 },
        ],
      },
    ],
    messages: [
      {
        role: "assistant",
        streaming: false,
        text: [
          "Already changed: [a](src/a.ts) and [win](F:/repo/src/a.ts).",
          "```md",
          "[fake-backtick](src/fake1.ts)",
          "```",
          "~~~",
          "[fake-tilde](src/fake2.ts)",
          "~~~",
          "````md",
          "```",
          "[fake-nested](src/fake3.ts)",
          "```",
          "[still-inside](src/fake4.ts)",
          "````",
          'Valid: [doc](<docs/my doc.md> "Doc Title"), [`inline.ts`](src/inline.ts), [ext](D:/outside/ref.md), [ext2](d:\\outside\\REF.md), [esc](../outside/escaped.ts).',
          "```ts",
          "[fake-unclosed](src/fake5.ts)",
        ].join("\n"),
      },
      {
        role: "assistant",
        streaming: true,
        text: "[streaming-skip](src/streaming.ts)",
      },
    ],
  });

  expect(result.changed).toHaveLength(4);
  const changedA = result.changed.find((entry) => entry.key === "rel:src/a.ts");
  expect(changedA).toMatchObject({
    relativePath: "src/a.ts",
    displayPath: "src/a.ts",
    directoryLabel: "src",
    additions: 6,
    deletions: 1,
  });
  expect(result.changed.find((entry) => entry.name === "README.md")?.directoryLabel).toBe("");
  expect(result.changed.find((entry) => entry.name === "adapter.ts")?.directoryLabel).toBe(
    "provider-acp/…/server",
  );
  expect(result.changed.find((entry) => entry.name === "index.ts")?.directoryLabel).toBe("web/src");

  expect(result.referenced.map((entry) => entry.displayPath)).toEqual([
    "F:/outside/escaped.ts",
    "D:/outside/ref.md",
    "src/inline.ts",
    "docs/my doc.md",
  ]);
  expect(result.referenced.find((entry) => entry.name === "escaped.ts")?.relativePath).toBeNull();
  expect(result.totalCount).toBe(8);
});
