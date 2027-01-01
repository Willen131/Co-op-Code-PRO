import { describe, expect, it } from "vite-plus/test";

import {
  classifyToolActivity,
  collectToolFilePaths,
  dedupeToolFilePaths,
  deriveToolActivityPresentation,
  detectSkillToolInvocation,
  dynamicToolSurface,
  dynamicToolTitle,
  mergeToolActivityData,
  normalizeSkillFilePath,
  parseSkillFilePath,
} from "./toolActivity.ts";
import { dynamicToolTitle as localizedTitle, formatReadToolLabel } from "./toolActivityCopy.ts";

describe("toolActivity", () => {
  it("normalizes quoted paths, file URIs, home prefixes and line ranges", () => {
    for (const prefix of ["~", "$HOME", "%USERPROFILE%", "$env:USERPROFILE"]) {
      expect(
        normalizeSkillFilePath(' "' + prefix + '\\.codex\\skills\\./Foo//SKILL.md:1-5" '),
      ).toBe("~/.codex/skills/foo/skill.md");
    }
    expect(normalizeSkillFilePath("/F:/skills/x/../Foo/SKILL.md#L12-L34")).toBe(
      "f:/skills/foo/skill.md",
    );
    expect(normalizeSkillFilePath("file:///F:/skills/Foo%20Bar/SKILL.md:9")).toBe(
      "f:/skills/foo bar/skill.md",
    );
    expect(normalizeSkillFilePath("file://Host/Share/skills/Bad%ZZ/SKILL.md")).toBe(
      "//host/share/skills/bad%zz/skill.md",
    );
    expect(normalizeSkillFilePath("file:///opt//skills/doc/SKILL.md")).toBe(
      "/opt/skills/doc/skill.md",
    );
    expect(normalizeSkillFilePath('"file:///opt/skills/doc/SKILL.md":42')).toBe(
      "/opt/skills/doc/skill.md",
    );
  });

  it("identifies plugin directories and opts into disabled skill files explicitly", () => {
    const path = "/plugins/Kit/skills/Review/SKILL.md.coop-disabled";
    expect(parseSkillFilePath(path)).toBeUndefined();
    expect(dynamicToolTitle("read_file", { path })).toBe("Skill: review");
    expect(formatReadToolLabel(path)).toBe("Skill: review");
    expect(parseSkillFilePath(path, { allowDisabledSuffix: true })).toEqual({
      normalizedPath: path.toLowerCase(),
      skillDirName: "review",
      inferredName: "review",
      pluginName: "kit",
      isDisabledFile: true,
      isKnownSkillsLayout: true,
    });
    expect(parseSkillFilePath("docs/SKILL.md")?.isKnownSkillsLayout).toBe(false);
    for (const ordinary of ["src/skills/index.ts", "skills/a/SKILL.md.bak", "skills/a/README.md"]) {
      expect(parseSkillFilePath(ordinary)).toBeUndefined();
    }
  });

  it("recognizes provider read paths in both timeline labels and activity summaries", () => {
    const path = "/providers/antigravity/hash/config/skills/Review/SKILL.md";
    for (const key of ["Path", "TargetFile", "AbsolutePath", "file", "skillPath", "skill_path"]) {
      const input = { [key]: path };
      expect(dynamicToolTitle("view_file", input)).toBe("Skill: review");
      expect(localizedTitle("view_file", input)).toBe("Skill: review");
      expect(deriveToolActivityPresentation({ data: { kind: "read", rawInput: input } })).toEqual({
        summary: "Skill: review",
      });
    }
    expect(formatReadToolLabel(path)).toBe("Skill: review");
    expect(
      deriveToolActivityPresentation({
        data: { kind: "read", toolName: "write_to_file", input: { path } },
      }).summary,
    ).not.toBe("Skill: review");
    expect(
      deriveToolActivityPresentation({ data: { toolName: "Write", rawInput: { path } } }).summary,
    ).not.toBe("Skill: review");
    expect(
      deriveToolActivityPresentation({
        data: {
          toolName: "Read",
          rawInput: { path },
          locations: [{ path: "README.md" }],
        },
      }).summary,
    ).not.toBe("Skill: review");
    expect(formatReadToolLabel(path, 1)).toBe("Read " + path + " +1 more");
    expect(dynamicToolTitle("read_multiple_files", { paths: [path, path + ":3"] })).toBe(
      "Skill: review",
    );
    expect(dynamicToolTitle("read_multiple_files", { paths: [path, "README.md"] })).toBeUndefined();
    expect(
      deriveToolActivityPresentation({ itemType: "file_change", data: { path } }).summary,
    ).toBe("Changed files");
  });

  it.each([
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
    "create_file",
    "edit",
    "Grep",
    "grep_search",
    "find_by_name",
    "Glob",
    "preview_changes",
    "thread_update",
    undefined,
  ])("does not infer a read from a skill path for %s", (toolName) => {
    const input = { path: ".agents/skills/doc/SKILL.md" };
    expect(dynamicToolTitle(toolName, input)).toBeUndefined();
    expect(deriveToolActivityPresentation({ data: { toolName, input } }).summary).not.toContain(
      "Skill:",
    );
  });

  it("prioritizes explicit invocations and rejects mixed or ambiguous file operations", () => {
    const path = ".agents/skills/doc/SKILL.md";
    for (const key of ["skill", "skillName", "skill_name", "name"]) {
      expect(
        detectSkillToolInvocation({
          toolName: "mcp__skill.run",
          input: { [key]: "Check", args: " foo ", path },
        }),
      ).toEqual({ kind: "tool", name: "Check", args: "foo" });
    }
    expect(detectSkillToolInvocation({ toolName: "Skill", input: { skill: "Foo" } })).toEqual({
      kind: "tool",
      name: "Foo",
    });
    expect(
      detectSkillToolInvocation({
        toolName: "Read",
        changedFiles: [path],
        input: { path: path + "#L3" },
      }),
    ).toEqual({ kind: "file_read", name: "doc", filePath: path });
    for (const other of [
      "src/skills/index.ts",
      "docs/SKILL.md",
      "skills/doc/SKILL.md.bak",
      "skills/skills/SKILL.md",
    ]) {
      expect(dynamicToolTitle("Read", { path: other })).toBeUndefined();
      expect(
        detectSkillToolInvocation({ toolName: "Read", changedFiles: [other], input: { path } }),
      ).toBeUndefined();
    }
    expect(
      detectSkillToolInvocation({
        toolName: "Read",
        changedFiles: [path, ".agents/skills/other/SKILL.md"],
      }),
    ).toBeUndefined();
  });

  it("classifies from kind and toolName without sniffing titles", () => {
    expect(classifyToolActivity({ data: { kind: "read" } })).toBe("read");
    expect(classifyToolActivity({ data: { toolName: "Grep" } })).toBe("search");
    expect(classifyToolActivity({ data: { toolName: "Read" } })).toBe("read");
    for (const toolName of ["github.read_file", "mongodb.find", "mcp__github__read_file"]) {
      expect(classifyToolActivity({ data: { toolName } })).toBe("other");
    }
    expect(classifyToolActivity({ title: "Find", data: {} })).toBe("other");
  });

  it("classifies Claude search tools ahead of their broad file-read request kind", () => {
    for (const toolName of ["Glob", "Grep", "LS"]) {
      expect(classifyToolActivity({ requestKind: "file-read", data: { toolName } })).toBe("search");
    }
    expect(classifyToolActivity({ requestKind: "file-read", data: { toolName: "Read" } })).toBe(
      "read",
    );
  });

  it("keeps the previous rawInput when a later update is empty and replaces it otherwise", () => {
    expect(
      mergeToolActivityData({ rawInput: { path: "src/a.ts" } }, { rawInput: {}, kind: "read" }),
    ).toEqual({
      rawInput: { path: "src/a.ts" },
      kind: "read",
    });
    expect(
      mergeToolActivityData({ rawInput: { path: "src/a.ts" } }, { rawInput: { startLine: 4 } }),
    ).toEqual({ rawInput: { startLine: 4 } });
  });

  it("recognizes computer-use REPL calls before result metadata exists", () => {
    expect(dynamicToolSurface("cua_repl.js", {})).toBe("computer");
    for (const name of ["node_repl.js", "js"]) {
      expect(dynamicToolSurface(name, { code: "await sky.get_app_state(app);" })).toBe("computer");
      expect(dynamicToolSurface(name, { code: "const sky = await import('@oai/sky');" })).toBe(
        "computer",
      );
      expect(dynamicToolSurface(name, { code: "await fs.readFile(path);" })).toBeUndefined();
    }
    expect(dynamicToolSurface("github.js", { code: "await sky.click(app);" })).toBeUndefined();
  });

  it("formats normalized plan tool summaries instead of raw prefixed names", () => {
    for (const name of ["update_steps", "Run update_steps"]) {
      const input = { steps: [{ title: "Compile", status: "failed" }] };
      expect(dynamicToolTitle(name, input)).toBe("Compile (0/1)");
      expect(
        deriveToolActivityPresentation({
          itemType: "dynamic_tool_call",
          title: name,
          data: { rawInput: input },
        }),
      ).toEqual({ summary: "Compile (0/1)" });
    }
    expect(
      dynamicToolTitle("Run mcp_coop-code_task_plan", {
        steps: [
          { title: "Inspect timeline", status: "completed" },
          { title: "Fix dedup", status: "in_progress" },
        ],
      }),
    ).toBe("Fix dedup (1/2)");
    expect(
      dynamicToolTitle("todowrite", {
        todos: [{ content: "Verify tests", status: "in_progress", activeForm: "Verifying tests" }],
      }),
    ).toBe("Verifying tests (0/1)");
    expect(
      dynamicToolTitle("write_todos", {
        todos: [{ content: "Audit diff", status: "pending" }],
      }),
    ).toBe("Audit diff (0/1)");
    expect(dynamicToolTitle("Run mcp_coop-code_task_plan", {})).toBe("Task plan");
    expect(
      deriveToolActivityPresentation({
        itemType: "dynamic_tool_call",
        title: "Run mcp_coop-code_task_plan",
        data: {
          toolName: "mcp_coop-code_task_plan",
          rawInput: {
            toolSummary: "Updating audit checklist",
            steps: [{ title: "Step 1", status: "in_progress" }],
          },
        },
      }),
    ).toEqual({ summary: "Updating audit checklist" });
  });

  it("deduplicates rawInput.Path and locations across workspaceRoot, Windows casing/slashes, file URIs, and line suffixes while keeping a readable path", () => {
    const winRoot = "F:\\Co-op Code PRO";
    expect(
      collectToolFilePaths(
        {
          rawInput: { Path: "F:\\Co-op Code PRO\\apps\\web\\src\\ClaudeFileReadCard.tsx" },
          locations: [
            { path: "apps/web/src/ClaudeFileReadCard.tsx:10-25" },
            { path: "file:///f:/co-op%20code%20pro/apps/web/src/claudefilereadcard.tsx#L1-L20" },
          ],
        },
        { workspaceRoot: winRoot },
      ),
    ).toEqual(["apps/web/src/ClaudeFileReadCard.tsx:10-25"]);

    expect(
      collectToolFilePaths(
        {
          locations: [{ path: "file:///F:/Co-op%20Code%20PRO/docs/My%20Notes.md#L4-L12" }],
          rawInput: { Path: "F:\\Co-op Code PRO\\docs\\My Notes.md" },
        },
        { workspaceRoot: winRoot },
      ),
    ).toEqual(["F:\\Co-op Code PRO\\docs\\My Notes.md"]);

    expect(
      collectToolFilePaths(
        {
          locations: [{ path: "f:/co-op code pro/src/App.tsx" }],
          rawInput: { Path: "F:\\Co-op Code PRO\\src\\App.tsx" },
        },
        { workspaceRoot: winRoot },
      ),
    ).toEqual(["F:\\Co-op Code PRO\\src\\App.tsx"]);

    expect(
      collectToolFilePaths(
        {
          locations: [{ path: "f:/co-op code pro/src/app.tsx" }],
          rawInput: { Path: "F:\\Co-op Code PRO\\src\\App.tsx" },
        },
        { workspaceRoot: winRoot },
      ),
    ).toEqual(["F:\\Co-op Code PRO\\src\\App.tsx"]);

    expect(
      collectToolFilePaths(
        {
          locations: [{ path: "file:///F:/Co-op%20Code%20PRO/src/Foo%20Bar.ts" }],
        },
        { workspaceRoot: winRoot },
      ),
    ).toEqual(["F:/Co-op Code PRO/src/Foo Bar.ts"]);

    expect(
      dedupeToolFilePaths(["/Users/alice/repo/src/App.tsx", "./src/App.tsx:12-30", "src/app.tsx"], {
        workspaceRoot: "/Users/alice/repo",
      }),
    ).toEqual(["/Users/alice/repo/src/App.tsx", "src/app.tsx"]);

    expect(
      deriveToolActivityPresentation({
        workspaceRoot: winRoot,
        data: {
          toolName: "read_file",
          rawInput: { Path: "F:\\Co-op Code PRO\\.agents\\skills\\Review\\SKILL.md" },
          locations: [{ path: ".agents/skills/review/SKILL.md#L1-L40" }],
        },
      }),
    ).toEqual({ summary: "Skill: review" });
  });
});
