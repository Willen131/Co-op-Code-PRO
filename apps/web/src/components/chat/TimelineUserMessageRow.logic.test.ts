import { describe, expect, it } from "vite-plus/test";
import { extractFoldedMessageSummary } from "./TimelineUserMessageRow.logic";

describe("extractFoldedMessageSummary", () => {
  it("prioritizes the task body after preset instructions and skills activation line", () => {
    const prompt =
      "Check OWASP issues only.\n\nActivate and follow these skills: `security-check`, `git-diff`.\n\nInspect auth middleware in apps/server";
    expect(extractFoldedMessageSummary(prompt)).toBe("Inspect auth middleware in apps/server");

    const preambleAfterSkills = [
      "Activate and follow these skills: `security-check`.",
      "",
      "## Role",
      "You are a strict reviewer.",
      "",
      "## Instructions",
      "Report only concrete bugs.",
      "",
      "Inspect auth middleware in apps/server",
    ].join("\n");
    expect(extractFoldedMessageSummary(preambleAfterSkills)).toBe(
      "Inspect auth middleware in apps/server",
    );

    const taskHeaderWithDivider = [
      "Activate and follow these skills: `debug`.",
      "",
      "## Task",
      "---",
      "",
      "Fix reconnect race",
    ].join("\n");
    expect(extractFoldedMessageSummary(taskHeaderWithDivider)).toBe("Fix reconnect race");
  });

  it("extracts task body after multi-paragraph role and instruction preambles", () => {
    const prompt = [
      "## Role",
      "You are a strict read-only code reviewer.",
      "",
      "## Instructions",
      "Report only concrete bugs and race conditions.",
      "",
      "## Audit WebSocket reconnect handling",
      "Check backoff reset when switching environments.",
    ].join("\n");
    expect(extractFoldedMessageSummary(prompt)).toBe("Audit WebSocket reconnect handling");
  });

  it("extracts task body from explicit Task and Chinese task markers", () => {
    expect(
      extractFoldedMessageSummary(
        "You are an expert debugger.\n\n## Task\n- Verify token refresh race on startup",
      ),
    ).toBe("Verify token refresh race on startup");

    expect(
      extractFoldedMessageSummary(
        "预设指令：仅做只读分析，不要改代码。\n\n任务：排查折叠气泡展开后文字重复的问题",
      ),
    ).toBe("排查折叠气泡展开后文字重复的问题");

    expect(
      extractFoldedMessageSummary(
        "你是资深安全审计专家。\n\n检查 apps/server/src/auth.ts 的鉴权逻辑",
      ),
    ).toBe("检查 apps/server/src/auth.ts 的鉴权逻辑");
  });

  it("falls back cleanly to the first non-empty line for plain or single-paragraph messages", () => {
    expect(
      extractFoldedMessageSummary(
        "Review finished\n\nThe migration drops the index before backfilling it.",
      ),
    ).toBe("Review finished");

    expect(extractFoldedMessageSummary("You are great at debugging")).toBe(
      "You are great at debugging",
    );

    expect(extractFoldedMessageSummary("\n\n  # Single heading task  \nDetails below")).toBe(
      "Single heading task",
    );
  });

  it("returns empty string for empty or whitespace-only inputs", () => {
    expect(extractFoldedMessageSummary("")).toBe("");
    expect(extractFoldedMessageSummary("   \r\n\t\n  ")).toBe("");
  });
});
