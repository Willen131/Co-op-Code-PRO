import "~/index.css";
import { expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { ClaudeCommandCard } from "./ClaudeCommandCard";
import { ClaudeFileDiffCard } from "./ClaudeFileDiffCard";
import { ClaudeFileReadCard } from "./ClaudeFileReadCard";
import { ClaudeThinkingBlock } from "./ClaudeThinkingBlock";
import { ClaudeToolCallCard } from "./ClaudeToolCallCard";
import { TimelineFileReadEntryRow } from "./TimelineClaudeReadAndThinkRows";
import { TimelineClaudeToolEntryRow } from "./TimelineClaudeToolEntryRow";
import { TimelineRowCtx, type TimelineWorkEntry } from "./timelineRowContext";
import {
  deriveCommandSummary,
  parseCleanStdout,
  tokenizeShellCode,
  unwrapShellCommand,
} from "./commandDisplay.logic";

it("renders unwrapped PowerShell command card, aligned stdout, and copies clean code", async () => {
  const raw =
    '"C:\\\\WINDOWS\\\\System32\\\\WindowsPowerShell\\\\v1.0\\\\powershell.exe" -NoProfile -NonInteractive -Command "Get-ChildItem -Path docs"';
  const unwrapped = unwrapShellCommand(raw);
  const summary = deriveCommandSummary(raw);
  const stdout = [
    "------------ ------",
    "报告汇总.md    923421",
    "2026-12-04T21:33:39.3518734+08:00",
  ].join("\n");

  await using screen = await render(
    <ClaudeCommandCard
      summary={summary}
      shellLabel={unwrapped.shellLabel}
      cleanCode={unwrapped.cleanCode}
      tokens={tokenizeShellCode(unwrapped.cleanCode)}
      parsedStdout={parseCleanStdout(stdout)}
    />,
  );
  using writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);

  expect(screen.container.textContent).toContain("列出目录文件 (docs)");
  expect(screen.container.textContent).not.toContain(">_");
  expect(screen.container.textContent).not.toContain("powershell.exe");

  await userEvent.click(screen.getByRole("button", { name: summary }));
  await expect.element(screen.getByText("PowerShell")).toBeVisible();
  expect(screen.container.textContent).toContain("Get-ChildItem -Path docs");
  expect(screen.container.textContent).not.toContain("------------");
  expect(screen.container.textContent).toContain("923,421 B (901.8 KB)");
  expect(screen.container.textContent).toContain("2026-12-04T21:33:39.351+08:00");

  await userEvent.click(screen.getByRole("button", { name: "Copy command" }));
  expect(writeText).toHaveBeenCalledWith("Get-ChildItem -Path docs");
  await expect.element(screen.getByRole("button", { name: "Copied" })).toBeVisible();
});

it("renders file diff card pill stats, unified diff lines, and open diff action", async () => {
  const onOpenDiff = vi.fn();
  await using screen = await render(
    <ClaudeFileDiffCard
      filePath="src/App.tsx"
      displayTitle="Changed src/App.tsx"
      additions={3}
      deletions={1}
      diffText={"@@ -1,2 +1,4 @@\n-const oldVal = 1;\n+const newVal = 2;"}
      onOpenDiff={onOpenDiff}
    />,
  );

  expect(screen.container.textContent).toContain("+3");
  expect(screen.container.textContent).toContain("-1");

  await userEvent.click(screen.getByRole("button", { name: "Changed src/App.tsx" }));
  await expect.element(screen.getByText("+const newVal = 2;")).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Open diff" }));
  expect(onOpenDiff).toHaveBeenCalledTimes(1);
});

it("renders api_delegate structured card, raw JSON toggle, and unescaped error well", async () => {
  await using screen = await render(
    <div>
      <ClaudeToolCallCard
        toolName="coop-code-direct.api_delegate"
        pollCount={3}
        workspaceRoot="F:/coop-code-release"
        rawInput={{
          task: {
            purpose: "research",
            display_title: "桌面壳、原生能力和安装器如何接线",
            objective: "梳理桌面主进程与预加载桥接细节",
          },
          context_refs: [
            {
              kind: "file",
              path: "F:/coop-code-release/apps/desktop/src/preload.ts",
              lines: { start: 1, end: 210 },
            },
          ],
          governance: { access: "read_only", max_tool_rounds: 8 },
        }}
        rawOutput={{
          stage: "finished",
          last_activity_at_ms: 1796000000000,
          context_limit_chars: null,
          result: { status: "completed", summary: "主进程通过 preload 暴露只读桥接接口。" },
        }}
      />
      <ClaudeToolCallCard
        toolName="mcp__custom__validate"
        defaultExpanded
        rawInput={{ governance: { max_tool_rounds: 99 } }}
        rawOutput={{
          error:
            'tool call error: tool call failed for `api_delegate`\\nCaused by:\\nMcp error: -32602: Invalid parameters: Expected <= 8 at \\"governance.max_tool_rounds\\"',
        }}
      />
    </div>,
  );

  const trigger = screen.getByRole("button", {
    name: "委派专家：桌面壳、原生能力和安装器如何接线",
  });
  expect(screen.container.textContent).toContain("已轮询 3 次");
  await userEvent.click(trigger);
  await expect.element(screen.getByText("API 委派 · 只读调研")).toBeVisible();
  expect(screen.container.textContent).toContain("apps/desktop/src/preload.ts:1-210");
  expect(screen.container.textContent).toContain("主进程通过 preload 暴露只读桥接接口。");
  expect(screen.container.textContent).not.toContain("context_limit_chars");
  expect(screen.container.textContent).not.toContain("1796000000000");

  await userEvent.click(screen.getByRole("button", { name: "原始 JSON" }));
  expect(screen.container.textContent).toContain('"display_title"');

  const errorWell = screen.container.querySelector("[data-claude-error-well]");
  expect(errorWell?.textContent).toContain(
    'Invalid parameters: Expected <= 8 at "governance.max_tool_rounds"',
  );
  expect(errorWell?.textContent).not.toContain("\\n");
});

it("renders file read dual-column card and subdued thinking rail without icons", async () => {
  const rawRead = [
    "/F:/coop-code-release/notes/notes.txt",
    "Showing lines 1-3 of 3",
    "1: 第一行介绍",
    "2:",
    "3: 第三行结尾",
  ].join("\n");

  await using screen = await render(
    <div>
      <ClaudeFileReadCard rawText={rawRead} workspaceRoot="F:/coop-code-release" />
      <ClaudeThinkingBlock markdown="**核对结论**：先检查所有活动流分支。" defaultExpanded />
    </div>,
  );
  using writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);

  await userEvent.click(screen.getByRole("button", { name: "读取 notes/notes.txt (第 1–3 行)" }));
  await expect.element(screen.getByText("1–3 / 共 3 行")).toBeVisible();
  expect(screen.container.textContent).not.toContain("/F:/coop-code-release");
  expect(screen.container.textContent).not.toContain("Showing lines");

  await userEvent.click(screen.getByRole("button", { name: "Copy contents" }));
  expect(writeText).toHaveBeenCalledWith("第一行介绍\n\n第三行结尾");
  expect(screen.container.querySelector("[data-claude-thinking-body]")?.textContent).toContain(
    "核对结论",
  );
});

it("unwraps coop_tool_call to real tool card with screenshot media and renders coop_tool_help as muted single-line collapsible row", async () => {
  await using screen = await render(
    <div>
      <ClaudeToolCallCard
        toolName="mcp__coop-code__coop_tool_call"
        title="mcp__coop-code__coop_tool_call"
        rawInput={{ tool: "preview_snapshot", args: { fullPage: true } }}
        rawOutput={{ ok: true }}
        mediaSlot={<img alt="Preview snapshot" src="data:image/png;base64,iVBORw0KGgo=" />}
      />
      <ClaudeToolCallCard
        toolName="mcp__coop-code__coop_tool_help"
        rawInput={{ group: "browser" }}
        rawOutput={"preview_open(url: string)\npreview_snapshot(fullPage?: boolean)"}
      />
    </div>,
  );

  const snapshotTrigger = screen.getByRole("button", { name: "Snapshot the preview page" });
  expect(screen.container.textContent).not.toContain("coop_tool_call");
  await userEvent.click(snapshotTrigger);
  await expect.element(screen.getByText("工具 · preview_snapshot")).toBeVisible();
  expect(screen.container.textContent).toContain("fullPage:");
  await expect.element(screen.getByRole("img", { name: "Preview snapshot" })).toBeVisible();

  const helpContainer = screen.container.querySelector("[data-coop-tool-help='true']");
  expect(helpContainer).not.toBeNull();
  expect(screen.container.querySelector("[data-coop-tool-help-body='true']")).toBeNull();
  const helpTrigger = screen.getByRole("button", {
    name: "Inspect available Co-op Code tools · browser",
  });
  await expect.element(helpTrigger).toHaveAttribute("aria-expanded", "false");

  await userEvent.click(helpTrigger);
  await expect.element(helpTrigger).toHaveAttribute("aria-expanded", "true");
  const helpBody = screen.container.querySelector("[data-coop-tool-help-body='true']");
  expect(helpBody?.textContent).toContain("preview_open(url: string)");
  expect(helpBody?.textContent).toContain("preview_snapshot(fullPage?: boolean)");
});

it("renders Skill: <name> for non-Claude SKILL.md reads and generic skill tools while keeping normal reads unchanged", async () => {
  const rowCtx = {
    activeThreadEnvironmentId: "env-local",
    turnItemSource: undefined,
    threadRef: null,
    onImageExpand: vi.fn(),
    onOpenThread: vi.fn(),
  } as unknown as React.ContextType<typeof TimelineRowCtx>;
  const antigravitySkillRead = {
    id: "entry-skill-read",
    label: "Read file",
    itemType: "dynamic_tool",
    toolTitle: "read_file",
    toolData: {
      input: { Path: "C:\\Users\\alice\\.codex\\skills\\code-skeleton\\SKILL.md" },
    },
    detail: "1: # Code Skeleton\n2: Extract compact file skeletons.",
  } as unknown as TimelineWorkEntry;
  const normalFileRead = {
    id: "entry-normal-read",
    label: "Read file",
    itemType: "dynamic_tool",
    toolTitle: "read_file",
    toolData: {
      input: { Path: "F:/coop-code-release/src/index.ts" },
    },
    detail: "1: export const ok = true;",
  } as unknown as TimelineWorkEntry;
  const genericSkillTool = {
    id: "entry-generic-skill",
    label: "load_skill",
    itemType: "dynamic_tool",
    toolTitle: "load_skill",
    toolData: {
      input: { skillName: "systematic-debugging", args: "trace" },
    },
    detail: "Loaded skill instructions",
  } as unknown as TimelineWorkEntry;

  await using screen = await render(
    <TimelineRowCtx value={rowCtx}>
      <TimelineFileReadEntryRow
        workEntry={antigravitySkillRead}
        workspaceRoot="F:/coop-code-release"
        expanded
        onToggle={vi.fn()}
        onInitialOutputReady={vi.fn()}
      />
      <TimelineFileReadEntryRow
        workEntry={normalFileRead}
        workspaceRoot="F:/coop-code-release"
        expanded={false}
        onToggle={vi.fn()}
        onInitialOutputReady={vi.fn()}
      />
      <TimelineClaudeToolEntryRow
        workEntry={genericSkillTool}
        workspaceRoot="F:/coop-code-release"
        expanded
        onToggle={vi.fn()}
        onInitialOutputReady={vi.fn()}
      />
    </TimelineRowCtx>,
  );

  await expect.element(screen.getByRole("button", { name: "Skill: code-skeleton" })).toBeVisible();
  expect(screen.container.textContent).toContain("Extract compact file skeletons.");
  await expect.element(screen.getByRole("button", { name: /src\/index\.ts/ })).toBeVisible();
  expect(screen.container.textContent).not.toContain("Skill: src");
  await expect
    .element(screen.getByRole("button", { name: "Skill: systematic-debugging" }))
    .toBeVisible();
  expect(screen.container.textContent).toContain("trace");
});
