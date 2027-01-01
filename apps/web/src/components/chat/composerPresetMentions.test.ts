import { ProviderInstanceId, type AgentPreset } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";
import {
  analyzeComposerPresetSubmission,
  expandComposerPresetDelegationPrompt,
  matchComposerPresetItems,
  promptTargetsVisionPreset,
  resolveComposerPreset,
} from "./composerPresetMentions";

function makePreset(id: string, name: string, overrides: Partial<AgentPreset> = {}): AgentPreset {
  return {
    id,
    name,
    modelSelection: {
      instanceId: ProviderInstanceId.make("claude"),
      model: "claude-sonnet-4-6",
    },
    readOnly: true,
    maxContextTokens: 64_000,
    maxTurnsFallback: 15,
    instructions: "Focus on auth boundaries.",
    ...overrides,
  };
}

const PRESETS: readonly AgentPreset[] = [
  makePreset("sec-audit", "Security Audit"),
  makePreset("fast-fix", "Fast Fix", {
    modelSelection: {
      instanceId: ProviderInstanceId.make("codex"),
      model: "gpt-5.4",
    },
    readOnly: false,
    maxContextTokens: null,
    instructions: "",
  }),
];

const CN_PRESETS: readonly AgentPreset[] = [
  makePreset("audit-basic", "代码体检", { instructions: "BASIC_AUDIT_SECRET_INSTRUCTIONS" }),
  makePreset("ro-audit", "只读代码体检", { instructions: "RO_AUDIT_SECRET_INSTRUCTIONS" }),
  makePreset("regex-helper", "正则", { instructions: "REGEX_SECRET_INSTRUCTIONS" }),
  makePreset("test-runner", "测试", { readOnly: false, instructions: "TEST_SECRET_INSTRUCTIONS" }),
  makePreset("frontend-dev", "前端", { readOnly: false, instructions: "FE_SECRET_INSTRUCTIONS" }),
  makePreset("sec-audit", "Security Audit", { instructions: "SEC_SECRET_INSTRUCTIONS" }),
  makePreset("fast-fix", "Fast Fix", {
    modelSelection: {
      instanceId: ProviderInstanceId.make("codex"),
      model: "gpt-5.4",
    },
    readOnly: false,
    instructions: "FAST_SECRET_INSTRUCTIONS",
  }),
];

describe("composerPresetMentions", () => {
  it("resolves presets by id or name and ranks menu candidates", () => {
    expect(resolveComposerPreset(PRESETS, "sec-audit")?.name).toBe("Security Audit");
    expect(resolveComposerPreset(PRESETS, "SEC-AUDIT")?.id).toBe("sec-audit");
    expect(resolveComposerPreset(PRESETS, "Fast Fix")?.id).toBe("fast-fix");
    expect(resolveComposerPreset(PRESETS, "fast fix")?.id).toBe("fast-fix");
    expect(resolveComposerPreset(PRESETS, "missing")).toBeNull();
    const precedencePresets: readonly AgentPreset[] = [
      makePreset("lower-name", "Target"),
      makePreset("other", "target"),
      makePreset("TARGET", "Another"),
      makePreset("target", "Exact ID"),
    ];
    expect(resolveComposerPreset(precedencePresets, "target")?.id).toBe("target");
    expect(resolveComposerPreset(precedencePresets.slice(0, 3), "target")?.id).toBe("TARGET");
    expect(resolveComposerPreset(precedencePresets.slice(0, 2), "target")?.id).toBe("other");
    expect(resolveComposerPreset(precedencePresets.slice(0, 1), "target")?.id).toBe("lower-name");

    const matches = matchComposerPresetItems(PRESETS, "sec");
    expect(matches).toHaveLength(1);
    expect(matches[0]).toMatchObject({
      id: "preset:sec-audit",
      type: "preset",
      label: "*Security Audit",
    });
  });

  it("expands preset:<id> into one-off delegate_task instructions with $skills stacking without overriding child target", () => {
    const basic = expandComposerPresetDelegationPrompt(
      "preset:sec-audit Audit the auth middleware",
      PRESETS,
    );
    expect(basic).toContain("*Security Audit Audit the auth middleware");
    expect(basic).toContain('`presetId: "sec-audit"`');
    expect(basic).not.toContain("target:");
    expect(basic).not.toContain("skills:");

    const combined = expandComposerPresetDelegationPrompt(
      "Delegate to model:codex/gpt-5.4-mini with preset:sec-audit and $owasp-top10",
      PRESETS,
    );
    expect(combined).toContain('`presetId: "sec-audit"`');
    expect(combined).not.toContain("target:");
    expect(combined).toContain('`skills: ["owasp-top10"]`');
  });

  it("leaves prompts without known presets untouched", () => {
    const raw = "2 * 3 = 6 and *unknown_token stays plain";
    expect(expandComposerPresetDelegationPrompt(raw, PRESETS)).toBe(raw);
  });

  it("prefers the longest complete preset name when names share a prefix", () => {
    const result = analyzeComposerPresetSubmission("用只读代码体检检查当前提交", CN_PRESETS);
    expect(result.kind).toBe("resolved");
    if (result.kind !== "resolved") return;
    expect(result.preset.id).toBe("ro-audit");
    expect(result.expandedPrompt).toContain('`presetId: "ro-audit"`');
    expect(result.expandedPrompt).toContain("检查当前提交");
    expect(result.expandedPrompt).not.toContain("RO_AUDIT_SECRET_INSTRUCTIONS");
  });

  it("supports quoted names, polite prefixes, case-insensitive English names, and let-action phrases", () => {
    const quoted = analyzeComposerPresetSubmission(
      "请帮我用「只读代码体检」预设来 检查当前提交",
      CN_PRESETS,
    );
    expect(quoted.kind).toBe("resolved");
    if (quoted.kind === "resolved") {
      expect(quoted.preset.id).toBe("ro-audit");
      expect(quoted.expandedPrompt.startsWith("检查当前提交\n\n")).toBe(true);
    }

    const english = analyzeComposerPresetSubmission("用 security audit 检查鉴权", CN_PRESETS);
    expect(english.kind).toBe("resolved");
    if (english.kind === "resolved") {
      expect(english.preset.id).toBe("sec-audit");
    }

    const letAction = analyzeComposerPresetSubmission("让只读代码体检帮我检查提交", CN_PRESETS);
    expect(letAction.kind).toBe("resolved");
    if (letAction.kind === "resolved") {
      expect(letAction.preset.id).toBe("ro-audit");
      expect(letAction.expandedPrompt.startsWith("帮我检查提交\n\n")).toBe(true);
    }
  });

  it("excludes negations, conditionals, questions, comparisons, and mid-sentence triggers", () => {
    const blockedCases = [
      "不要用只读代码体检",
      "先别用只读代码体检检查",
      "请不要用只读代码体检检查当前提交",
      "如果用只读代码体检检查会怎样",
      "用只读代码体检会改文件吗？",
      "使用只读代码体检能改代码吗",
      "用只读代码体检好还是代码体检好？",
      "用只读代码体检和代码体检有什么区别",
      "这个预设怎么用",
      "先解释报错，再用只读代码体检检查",
      "用不存在的预设检查当前提交",
    ];
    for (const prompt of blockedCases) {
      const result = analyzeComposerPresetSubmission(prompt, CN_PRESETS);
      expect(result, prompt).toEqual({ kind: "passthrough", expandedPrompt: prompt });
    }
  });

  it("prevents unquoted right-boundary hijacking and causative state clauses", () => {
    const blockedCases = [
      "用正则表达式提取邮箱",
      "请使用测试数据验证",
      "让前端页面居中",
      "让「前端」页面居中",
      "让测试通过",
    ];
    for (const prompt of blockedCases) {
      const result = analyzeComposerPresetSubmission(prompt, CN_PRESETS);
      expect(result, prompt).toEqual({ kind: "passthrough", expandedPrompt: prompt });
    }
  });

  it("ignores leading inline code, fenced code blocks, and blockquotes, while tolerating code inside tasks", () => {
    const ignored = [
      "`用只读代码体检` 检查一下",
      "```\n用只读代码体检检查\n```",
      "> 用只读代码体检检查",
    ];
    for (const prompt of ignored) {
      const result = analyzeComposerPresetSubmission(prompt, CN_PRESETS);
      expect(result, prompt).toEqual({ kind: "passthrough", expandedPrompt: prompt });
    }

    const withCodeTask = analyzeComposerPresetSubmission(
      "用只读代码体检检查：\n```ts\nconst x = ok ? a : b; // 会改文件吗？\n```",
      CN_PRESETS,
    );
    expect(withCodeTask.kind).toBe("resolved");
  });

  it("keeps explicit *preset and preset:<id> behavior and resolves coexistence priority", () => {
    const starOnly = analyzeComposerPresetSubmission("*只读代码体检 检查当前提交", CN_PRESETS);
    expect(starOnly.kind).toBe("resolved");
    if (starOnly.kind === "resolved") {
      expect(starOnly.preset.id).toBe("ro-audit");
      expect(starOnly.presets.map((preset) => preset.id)).toEqual(["ro-audit"]);
      expect(starOnly.expandedPrompt).toContain("*只读代码体检 检查当前提交");
      expect(starOnly.expandedPrompt).toContain('`presetId: "ro-audit"`');
    }

    const canonicalOnly = analyzeComposerPresetSubmission(
      "preset:ro-audit 检查当前提交",
      CN_PRESETS,
    );
    expect(canonicalOnly.kind).toBe("resolved");
    if (canonicalOnly.kind === "resolved") {
      expect(canonicalOnly.preset.id).toBe("ro-audit");
      expect(canonicalOnly.presets.map((preset) => preset.id)).toEqual(["ro-audit"]);
      expect(canonicalOnly.expandedPrompt).toContain("*只读代码体检 检查当前提交");
      expect(canonicalOnly.expandedPrompt).toContain('`presetId: "ro-audit"`');
    }

    const sameCoexist = analyzeComposerPresetSubmission(
      "用只读代码体检 preset:ro-audit 检查提交",
      CN_PRESETS,
    );
    expect(sameCoexist.kind).toBe("resolved");
    if (sameCoexist.kind === "resolved") {
      expect(sameCoexist.presets.map((preset) => preset.id)).toEqual(["ro-audit"]);
      expect(sameCoexist.expandedPrompt.match(/delegate_task/g)).toHaveLength(1);
      expect(sameCoexist.expandedPrompt).toContain('`presetId: "ro-audit"`');
    }

    const diffCoexist = analyzeComposerPresetSubmission(
      "用只读代码体检 preset:fast-fix 检查提交",
      CN_PRESETS,
    );
    expect(diffCoexist.kind).toBe("resolved");
    if (diffCoexist.kind === "resolved") {
      expect(diffCoexist.preset.id).toBe("fast-fix");
      expect(diffCoexist.presets.map((preset) => preset.id)).toEqual(["fast-fix"]);
      expect(diffCoexist.expandedPrompt.match(/delegate_task/g)).toHaveLength(1);
      expect(diffCoexist.expandedPrompt).toContain('`presetId: "fast-fix"`');
      expect(diffCoexist.expandedPrompt).not.toContain('`presetId: "ro-audit"`');
    }
  });

  it("preserves @file, $skill, model references and multiline text without preset instructions", () => {
    const prompt = [
      "请用「只读代码体检」预设来 @src/app.ts $owasp model:codex/gpt-5.4-mini",
      "检查鉴权边界",
      "并给出修复建议",
    ].join("\n");
    const result = analyzeComposerPresetSubmission(prompt, CN_PRESETS);
    expect(result.kind).toBe("resolved");
    if (result.kind !== "resolved") return;
    expect(result.preset.id).toBe("ro-audit");
    expect(result.presets.map((preset) => preset.id)).toEqual(["ro-audit"]);
    expect(result).not.toHaveProperty("oneOffModelMention");
    expect(result.expandedPrompt).toContain(
      "@src/app.ts $owasp model:codex/gpt-5.4-mini\n检查鉴权边界\n并给出修复建议",
    );
    expect(result.expandedPrompt).toContain('`presetId: "ro-audit"`');
    expect(result.expandedPrompt).not.toContain("target:");
    expect(result.expandedPrompt).toContain('`skills: ["owasp"]`');
    expect(result.expandedPrompt).not.toContain("RO_AUDIT_SECRET_INSTRUCTIONS");
  });

  it("accepts explicit delegation cues for sentence-initial names and IDs", () => {
    for (const prefix of [
      "Use Security Audit to ",
      "Please RUN sec-audit preset to ",
      "Invoke the Security Audit agent: ",
      "call SEC-AUDIT, ",
      'Let "Security Audit" ',
      "use ‘sec-audit’ to ",
      "请调用sec-audit预设：",
      "使用「Security Audit」来 ",
    ]) {
      const body = "review model:codex/gpt-5.4 and $owasp\n@src/app.ts";
      const result = analyzeComposerPresetSubmission(prefix + body, PRESETS);
      expect(result.kind, prefix).toBe("resolved");
      if (result.kind !== "resolved") continue;
      expect(result.preset.id).toBe("sec-audit");
      expect(result.expandedPrompt.startsWith(body + "\n\n")).toBe(true);
      expect(result.expandedPrompt).toContain('presetId: "sec-audit"');
    }
    expect(
      analyzeComposerPresetSubmission("Use Security Audit preset model:codex/gpt-5.4", PRESETS),
    ).toEqual({
      kind: "missing-task",
      presetName: "Security Audit",
    });
  });

  it("leaves shell commands, filenames, questions, conditions and comparisons untouched", () => {
    const presets = [...PRESETS, makePreset("cargo", "Cargo"), makePreset("git", "Git")];
    const blocked = [
      "run cargo test",
      "use git status",
      "use git to status",
      "use git: status",
      "run cargo --release",
      'run "cargo" --release',
      "use git agent --help",
      "run cargo.toml to check",
      "run cargo/bin to test",
      "run cargo\\bin to test",
      "run cargo-test to verify",
      "run cargoagent to check",
      "run cargo to check.py",
      "run cargo preset.json",
      "use git agent: --help",
      "run cargo: test.sh",
      "let cargo test",
      "use git review",
      "call git to review?",
      "use git preset vs cargo",
      "run git agent versus cargo",
      "call git agent or cargo",
      "invoke git preset better than cargo",
      "use git preset difference from cargo",
      "let git preset: should I check",
      "use git preset: do not check",
      "I want to use git to review",
      "use git to check？",
      ...[
        "don't",
        "do not",
        "never",
        "avoid",
        "if",
        "when",
        "why",
        "how",
        "what",
        "should",
        "can",
        "could",
        "would",
        "is",
        "does",
      ].map((word) => word + " use git to check"),
    ];
    for (const prompt of blocked) {
      expect(analyzeComposerPresetSubmission(prompt, presets), prompt).toEqual({
        kind: "passthrough",
        expandedPrompt: prompt,
      });
    }
  });

  it("keeps exact star IDs when duplicate display names would be ambiguous", () => {
    const presets = [
      makePreset("ro-claude", "Review"),
      makePreset("ro-codex", "Review"),
      makePreset("first", "Security Audit"),
      makePreset("second", "Security Audit"),
    ];
    expect(resolveComposerPreset(presets, "Review")).toBeNull();
    for (const prompt of ["*Review inspect", "Use Review to inspect", "请用Review检查"]) {
      expect(analyzeComposerPresetSubmission(prompt, presets)).toMatchObject({
        kind: "ambiguous",
        candidates: [presets[0], presets[1]],
      });
    }
    for (const prompt of ["*ro-codex inspect", "preset:ro-codex inspect", "*Review inspect"]) {
      const result = analyzeComposerPresetSubmission(
        prompt,
        presets,
        prompt.startsWith("*Review") ? { selectedPresetId: "ro-codex" } : {},
      );
      expect(result.kind, prompt).toBe("resolved");
      if (result.kind !== "resolved") continue;
      expect(result.presets.map((p) => p.id)).toEqual(["ro-codex"]);
      expect(result.expandedPrompt).toContain('presetId: "ro-codex"');
      expect(result.expandedPrompt).not.toContain("ro-claude");
    }
    const prompt = "*Review *Security Audit inspect";
    expect(
      analyzeComposerPresetSubmission(prompt, presets, { selectedPresetIds: ["ro-codex"] }),
    ).toMatchObject({
      kind: "ambiguous",
      candidates: [presets[2], presets[3]],
    });
    const resolved = analyzeComposerPresetSubmission(prompt, presets, {
      selectedPresetIds: ["ro-codex", "second"],
    });
    expect(resolved.kind).toBe("resolved");
    if (resolved.kind === "resolved") {
      expect(resolved.presets.map((p) => p.id)).toEqual(["ro-codex", "second"]);
      expect(resolved.expandedPrompt).toContain("*Review *Security Audit inspect");
    }
  });

  it("returns ambiguous for duplicate preset names and resolves once selectedPresetId is chosen", () => {
    const duplicates: readonly AgentPreset[] = [
      makePreset("ro-claude", "只读代码体检"),
      makePreset("ro-codex", "只读代码体检", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex"),
          model: "gpt-5.4",
        },
        readOnly: false,
      }),
    ];

    const ambiguous = analyzeComposerPresetSubmission("用只读代码体检检查当前提交", duplicates);
    expect(ambiguous.kind).toBe("ambiguous");
    if (ambiguous.kind === "ambiguous") {
      expect(ambiguous.presetName).toBe("只读代码体检");
      expect(ambiguous.candidates.map((preset) => preset.id)).toEqual(["ro-claude", "ro-codex"]);
    }

    const resolved = analyzeComposerPresetSubmission("用只读代码体检检查当前提交", duplicates, {
      selectedPresetId: "ro-codex",
    });
    expect(resolved.kind).toBe("resolved");
    if (resolved.kind === "resolved") {
      expect(resolved.preset.id).toBe("ro-codex");
      expect(resolved.expandedPrompt).toContain('`presetId: "ro-codex"`');
    }
  });

  it("blocks missing tasks unless an inline @file mention or attachment is present", () => {
    expect(analyzeComposerPresetSubmission("请用只读代码体检", CN_PRESETS)).toEqual({
      kind: "missing-task",
      presetName: "只读代码体检",
    });

    for (const remainder of [
      "model:codex/gpt-5.4-mini",
      "model:codex/gpt-5.4-mini, model:claude/claude-sonnet-4-6 $owasp",
    ]) {
      expect(analyzeComposerPresetSubmission(`请用只读代码体检 ${remainder}`, CN_PRESETS)).toEqual({
        kind: "missing-task",
        presetName: "只读代码体检",
      });
    }

    const withFileMention = analyzeComposerPresetSubmission(
      "请用只读代码体检 @src/app.ts",
      CN_PRESETS,
    );
    expect(withFileMention.kind).toBe("resolved");
    if (withFileMention.kind === "resolved") {
      expect(withFileMention.expandedPrompt).toContain("@src/app.ts");
      expect(withFileMention.expandedPrompt).toContain('`presetId: "ro-audit"`');
    }

    const withAttachment = analyzeComposerPresetSubmission("请用只读代码体检", CN_PRESETS, {
      hasAttachments: true,
    });
    expect(withAttachment.kind).toBe("resolved");
    if (withAttachment.kind === "resolved") {
      expect(withAttachment.expandedPrompt).toContain('`presetId: "ro-audit"`');
    }
  });

  it("resolves multi *preset (*vision + *scout) with parallel directives and forwards attachmentIds only to vision presets", () => {
    const multiPresets: readonly AgentPreset[] = [
      makePreset("vision", "Vision", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("claude"),
          model: "claude-sonnet-4-6",
        },
      }),
      makePreset("scout", "Scout", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex"),
          model: "deepseek-v4.1-flash[1m]",
        },
      }),
    ];

    const result = analyzeComposerPresetSubmission(
      "*vision *scout check this layout",
      multiPresets,
      {
        hasImageAttachments: true,
        imageAttachmentIds: ["att_img_1", "att_img_2"],
      },
    );
    expect(result.kind).toBe("resolved");
    if (result.kind !== "resolved") return;
    expect(result.preset.id).toBe("vision");
    expect(result.presets.map((preset) => preset.id)).toEqual(["vision", "scout"]);
    expect(result.expandedPrompt).toContain("parallel `delegate_task` calls");
    const lines = result.expandedPrompt.split("\n");
    const visionLine = lines.find((line) => line.includes('`presetId: "vision"`')) ?? "";
    const scoutLine = lines.find((line) => line.includes('`presetId: "scout"`')) ?? "";
    expect(visionLine).toContain('`attachmentIds: ["att_img_1","att_img_2"]`');
    expect(scoutLine).not.toContain("attachmentIds");
    expect(scoutLine).toContain("omit image attachments");
    expect(promptTargetsVisionPreset("*vision *scout check this layout", multiPresets)).toBe(true);
    expect(promptTargetsVisionPreset("*scout check auth", multiPresets)).toBe(false);
  });

  it("resolves multi *preset (*scout + *reviewer) into parallel directives", () => {
    const multiPresets: readonly AgentPreset[] = [
      makePreset("scout", "Scout", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex"),
          model: "deepseek-v4.1-flash[1m]",
        },
      }),
      makePreset("reviewer", "Reviewer", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("claude"),
          model: "claude-sonnet-4-6",
        },
      }),
    ];

    const result = analyzeComposerPresetSubmission("*scout *reviewer audit auth", multiPresets);
    expect(result.kind).toBe("resolved");
    if (result.kind !== "resolved") return;
    expect(result.preset.id).toBe("scout");
    expect(result.presets.map((preset) => preset.id)).toEqual(["scout", "reviewer"]);
    expect(result.expandedPrompt).toContain("Launch 2 parallel `delegate_task` calls");
    expect(result.expandedPrompt).toContain('`presetId: "scout"`');
    expect(result.expandedPrompt).toContain('`presetId: "reviewer"`');
  });

  it("keeps model references in the prompt alongside independent preset directives", () => {
    const multiPresets: readonly AgentPreset[] = [
      makePreset("scout", "Scout", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("codex"),
          model: "deepseek-v4.1-flash[1m]",
        },
      }),
      makePreset("reviewer", "Reviewer", {
        modelSelection: {
          instanceId: ProviderInstanceId.make("claude"),
          model: "claude-sonnet-4-6",
        },
      }),
    ];

    const withPresets = analyzeComposerPresetSubmission(
      "model:codex/gpt-5.4-mini *scout *reviewer audit auth",
      multiPresets,
    );
    expect(withPresets.kind).toBe("resolved");
    if (withPresets.kind !== "resolved") return;
    expect(withPresets.presets.map((preset) => preset.id)).toEqual(["scout", "reviewer"]);
    expect(withPresets).not.toHaveProperty("oneOffModelMention");
    expect(withPresets.expandedPrompt).toContain("model:codex/gpt-5.4-mini");
    expect(withPresets.expandedPrompt).not.toContain("target:");

    const prompt = "model:codex/gpt-5.4-mini explain this diff";
    for (const presets of [multiPresets, []]) {
      expect(analyzeComposerPresetSubmission(prompt, presets)).toEqual({
        kind: "passthrough",
        expandedPrompt: prompt,
      });
    }
  });
});
