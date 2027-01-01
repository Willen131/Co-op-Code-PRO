import {
  EnvironmentId,
  NodeId,
  RunId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";

type DynamicToolItem = Extract<OrchestrationV2TurnItem, { readonly type: "dynamic_tool" }>;
import * as DateTime from "effect/DateTime";
import { AsyncResult, Atom } from "effect/reactivity";
import { GTProvider, initializeGT } from "gt-react";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeAll, describe, expect, it, vi } from "vite-plus/test";

import { ClaudeFileReadCard } from "./ClaudeFileReadCard";
import { TimelineFileReadEntryRow } from "./TimelineClaudeReadAndThinkRows";
import { TimelineRowCtx, type TimelineWorkEntry } from "./timelineRowContext";

beforeAll(() => {
  initializeGT({
    defaultLocale: "en",
    locales: ["en"],
    loadTranslations: async () => ({}),
  });
});

function renderHtml(node: ReactNode): string {
  return renderToStaticMarkup(
    <GTProvider locale="en" translations={{}}>
      {node}
    </GTProvider>,
  );
}

const NOW = DateTime.makeUnsafe("2026-12-30T10:00:00.000Z");
const ENV_ID = EnvironmentId.make("env-local");
const THREAD_ID = ThreadId.make("thread-file-read");

function makeRowCtx(detailResult?: AsyncResult.AsyncResult<{ readonly item: null }, unknown>) {
  return {
    activeThreadEnvironmentId: ENV_ID,
    turnItemSource: detailResult ? { detail: () => Atom.make(detailResult) } : undefined,
    threadRef: null,
    onImageExpand: vi.fn(),
    onOpenThread: vi.fn(),
  } as unknown as React.ContextType<typeof TimelineRowCtx>;
}

function makeWireItem(overrides: Partial<DynamicToolItem> = {}): DynamicToolItem {
  return {
    id: TurnItemId.make("item-read-1"),
    threadId: THREAD_ID,
    runId: RunId.make("run-1"),
    nodeId: NodeId.make("node-1"),
    providerThreadId: null,
    providerTurnId: null,
    nativeItemRef: null,
    parentItemId: null,
    ordinal: 1,
    type: "dynamic_tool",
    status: "completed",
    title: null,
    toolName: "read_file",
    input: { Path: "F:\\sample-workspace\\src\\App.tsx", StartLine: 10, EndLine: 20 },
    startedAt: NOW,
    completedAt: NOW,
    updatedAt: NOW,
    ...overrides,
  };
}

describe("ClaudeFileReadCard", () => {
  it("expands failed reads without output body to show cleaned path, range, params, and error styles", () => {
    const html = renderHtml(
      <ClaudeFileReadCard
        failed
        defaultExpanded
        rawText={null}
        filePath="F:\\sample-workspace\\src\\missing.ts"
        filePaths={["file:///f:/sample-workspace/src/Missing.ts#L10-L20", "src/missing.ts"]}
        workspaceRoot="F:\\sample-workspace"
        startLine={10}
        endLine={20}
        rawInput={{
          Path: "F:\\sample-workspace\\src\\missing.ts",
          StartLine: 10,
          EndLine: 20,
          encoding: "utf-8",
        }}
      />,
    );

    expect(html).toContain('role="button"');
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain('data-failed="true"');
    expect(html).toContain('data-error="true"');
    expect(html).toContain('data-claude-error-well="true"');
    expect(html).toContain('role="alert"');
    expect(html).toContain("src/missing.ts");
    expect(html).toContain("10–20");
    expect(html).toContain("encoding:");
    expect(html).toContain("utf-8");
  });

  it("stays non-expandable when failed without any body, error, or request context", () => {
    const html = renderHtml(<ClaudeFileReadCard failed rawText={null} />);
    expect(html).not.toContain('role="button"');
    expect(html).toContain('data-failed="true"');
  });
});

describe("TimelineFileReadEntryRow", () => {
  it("deduplicates rawInput.Path and locations and marks outputOmitted items expandable before fetch", () => {
    const wireItem = makeWireItem({
      outputOmitted: true,
      input: {
        rawInput: { Path: "F:\\sample-workspace\\src\\App.tsx" },
        locations: [{ path: "file:///f:/sample-workspace/src/app.tsx#L1-L5" }],
      },
    });
    const workEntry = {
      id: "entry-omitted",
      label: "Read file",
      itemType: "dynamic_tool",
      toolTitle: "read_file",
      projectedItem: { item: wireItem, sourceThreadId: THREAD_ID, sourceItemId: wireItem.id },
      toolData: {
        rawInput: { Path: "F:\\sample-workspace\\src\\App.tsx" },
        locations: [{ path: "src/App.tsx:1-5" }],
      },
    } as unknown as TimelineWorkEntry;

    const html = renderHtml(
      <TimelineRowCtx value={makeRowCtx()}>
        <TimelineFileReadEntryRow
          workEntry={workEntry}
          workspaceRoot="F:\\sample-workspace"
          expanded={false}
          onToggle={vi.fn()}
          onInitialOutputReady={vi.fn()}
        />
      </TimelineRowCtx>,
    );

    expect(html).toContain('role="button"');
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain("读取 src/App.tsx");
    expect(html).not.toContain("等 2 个文件");
  });

  it("marks failed reads with request context expandable and renders failure well without output text", () => {
    const wireItem = makeWireItem({
      status: "failed",
      input: { Path: "F:\\sample-workspace\\src\\secret.ts", offset: 5, limit: 15 },
    });
    const workEntry = {
      id: "entry-failed",
      label: "Read file",
      itemType: "dynamic_tool",
      toolTitle: "read_file",
      toolLifecycleStatus: "failed",
      projectedItem: { item: wireItem, sourceThreadId: THREAD_ID, sourceItemId: wireItem.id },
    } as unknown as TimelineWorkEntry;

    const html = renderHtml(
      <TimelineRowCtx value={makeRowCtx()}>
        <TimelineFileReadEntryRow
          workEntry={workEntry}
          workspaceRoot="F:\\sample-workspace"
          expanded
          onToggle={vi.fn()}
          onInitialOutputReady={vi.fn()}
        />
      </TimelineRowCtx>,
    );

    expect(html).toContain('role="button"');
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain('data-failed="true"');
    expect(html).toContain('data-error="true"');
    expect(html).toContain('data-claude-error-well="true"');
    expect(html).toContain("src/secret.ts");
    expect(html).toContain("offset:");
    expect(html).toContain("limit:");
  });

  it("keeps completed empty reads non-expandable when not omitted, failed, or errored", () => {
    const wireItem = makeWireItem({ outputOmitted: false, output: undefined });
    const workEntry = {
      id: "entry-empty-completed",
      label: "Read file",
      itemType: "dynamic_tool",
      toolTitle: "read_file",
      projectedItem: { item: wireItem, sourceThreadId: THREAD_ID, sourceItemId: wireItem.id },
    } as unknown as TimelineWorkEntry;

    const html = renderHtml(
      <TimelineRowCtx value={makeRowCtx()}>
        <TimelineFileReadEntryRow
          workEntry={workEntry}
          workspaceRoot="F:\\sample-workspace"
          expanded={false}
          onToggle={vi.fn()}
          onInitialOutputReady={vi.fn()}
        />
      </TimelineRowCtx>,
    );

    expect(html).not.toContain('role="button"');
  });

  it("marks omitted reads with missing detail as expandable and renders output error alert", () => {
    const wireItem = makeWireItem({
      outputOmitted: true,
      input: { Path: "F:\\sample-workspace\\src\\gone.ts" },
    });
    const workEntry = {
      id: "entry-missing-detail",
      label: "Read file",
      itemType: "dynamic_tool",
      toolTitle: "read_file",
      projectedItem: { item: wireItem, sourceThreadId: THREAD_ID, sourceItemId: wireItem.id },
    } as unknown as TimelineWorkEntry;

    const html = renderHtml(
      <TimelineRowCtx value={makeRowCtx(AsyncResult.success({ item: null }))}>
        <TimelineFileReadEntryRow
          workEntry={workEntry}
          workspaceRoot="F:\\sample-workspace"
          expanded
          onToggle={vi.fn()}
          onInitialOutputReady={vi.fn()}
        />
      </TimelineRowCtx>,
    );

    expect(html).toContain('role="button"');
    expect(html).toContain('data-claude-error-well="true"');
    expect(html).toContain('role="alert"');
    expect(html).toContain("Output is no longer available.");
  });
});
