import "~/index.css";

import {
  EnvironmentId,
  type OrchestrationV2GetNativeChildWorkResult,
  type OrchestrationV2NativeChildWork,
  ThreadId,
} from "@coop-code/contracts";
import { useSyncExternalStore } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

const queryState = vi.hoisted(() => ({
  data: undefined as OrchestrationV2GetNativeChildWorkResult | undefined,
  error: null as string | null,
  isPending: false,
  version: 0,
  onRefresh: undefined as (() => void) | undefined,
  listeners: new Set<() => void>(),
}));

vi.mock(import("../../state/orchestration"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    orchestrationEnvironment: {
      ...actual.orchestrationEnvironment,
      nativeChildWork: () => ({}),
    } as never,
  };
});

vi.mock(import("../../state/query"), async (original) => ({
  ...(await original()),
  useEnvironmentQuery: (() => {
    useSyncExternalStore(
      (listener) => {
        queryState.listeners.add(listener);
        return () => queryState.listeners.delete(listener);
      },
      () => queryState.version,
    );
    return {
      data: queryState.data,
      error: queryState.error,
      isPending: queryState.isPending,
      refresh: () => {
        queryState.onRefresh?.();
        queryState.version += 1;
        for (const listener of queryState.listeners) listener();
      },
    };
  }) as never,
}));

import { render } from "../../../test/render";
import { HostImageUrlContext } from "./hostImageUrl";
import { NativeChildWorkDialog } from "./NativeChildWorkDialog";

const ENV_ID = EnvironmentId.make("env-1");
const THREAD_ID = ThreadId.make("thread-1");
const PIXEL_DATA_URL =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

function setup(children: ReadonlyArray<OrchestrationV2NativeChildWork>, onRefresh?: () => void) {
  queryState.data = { children };
  queryState.error = null;
  queryState.isPending = false;
  queryState.version = 0;
  queryState.onRefresh = onRefresh;
  queryState.listeners.clear();
}

async function openDialog() {
  await userEvent.click(page.getByRole("button", { name: "Subagent work" }));
  await expect.element(page.getByRole("dialog", { name: "Subagent work" })).toBeVisible();
}

describe("NativeChildWorkDialog", () => {
  it("renders collapsed by default, expands tool details on click, and copies output", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    using _clipboard = vi.spyOn(navigator.clipboard, "writeText").mockImplementation(writeText);
    setup([
      {
        conversationId: "child-1",
        role: "Code Reader",
        prompt: "Inspect README marker",
        truncated: false,
        status: "completed",
        steps: [
          {
            index: 1,
            type: "PLANNER_RESPONSE",
            status: "DONE",
            text: null,
            thinking: "Need to inspect README first.",
            toolCalls: [
              { id: "tc-1", name: "read_file", input: '{"Path":"F:\\\\Repo\\\\README.md"}' },
            ],
          },
          {
            index: 2,
            type: "GENERIC",
            status: "DONE",
            toolCallId: "tc-1",
            text: "line 1\nmarker=4242",
            toolCalls: [],
          },
          {
            index: 3,
            type: "PLANNER_RESPONSE",
            status: "DONE",
            text: "Found marker 4242.",
            toolCalls: [],
          },
        ],
      },
    ]);

    await using screen = await render(
      <NativeChildWorkDialog environmentId={ENV_ID} threadId={THREAD_ID} />,
    );
    await openDialog();

    await expect.element(page.getByText("Found marker 4242.")).toBeVisible();
    await expect.element(page.getByText("marker=4242")).not.toBeInTheDocument();
    await expect.element(page.getByText("Need to inspect README first.")).not.toBeInTheDocument();

    await userEvent.click(page.getByRole("button", { name: "Read 1 file" }));
    const callTrigger = page.getByRole("button", { name: /read_file · F:\\Repo\\README\.md/ });
    await expect.element(callTrigger).toBeVisible();
    await userEvent.click(callTrigger);

    await expect.element(page.getByText('{"Path":"F:\\\\Repo\\\\README.md"}')).toBeVisible();
    await expect.element(page.getByText(/marker=4242/)).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Copy output" }));
    await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith("line 1\nmarker=4242"));
    expect(screen).toBeDefined();
  });

  it("slices long output with Show all and Show less controls", async () => {
    const longOutput = Array.from({ length: 1_005 }, (_, idx) => `row-${idx + 1}`).join("\n");
    setup([
      {
        conversationId: "child-long",
        role: "Log Reader",
        prompt: "Read huge log",
        truncated: false,
        status: "completed",
        steps: [
          {
            index: 1,
            type: "PLANNER_RESPONSE",
            status: "DONE",
            text: null,
            toolCalls: [{ id: "tc-long", name: "read_file", input: '{"Path":"huge.log"}' }],
          },
          {
            index: 2,
            type: "GENERIC",
            status: "DONE",
            toolCallId: "tc-long",
            text: longOutput,
            toolCalls: [],
          },
        ],
      },
    ]);

    await using _screen = await render(
      <NativeChildWorkDialog environmentId={ENV_ID} threadId={THREAD_ID} />,
    );
    await openDialog();
    await userEvent.click(page.getByRole("button", { name: "Read 1 file" }));
    await userEvent.click(page.getByRole("button", { name: /read_file · huge\.log/ }));

    await expect.element(page.getByText(/row-1\b/)).toBeVisible();
    await expect.element(page.getByText(/row-1005/)).not.toBeInTheDocument();
    await userEvent.click(page.getByRole("button", { name: "Show all (1005 lines)" }));
    await expect.element(page.getByText(/row-1005/)).toBeVisible();
    await userEvent.click(page.getByRole("button", { name: "Show less" }));
    await expect.element(page.getByText(/row-1005/)).not.toBeInTheDocument();
  });

  it("preserves expansion across Refresh when earlier steps truncate and new steps arrive", async () => {
    const stepCall = {
      index: 10,
      type: "PLANNER_RESPONSE",
      status: "DONE",
      text: null,
      toolCalls: [{ id: "tc-keep", name: "read_file", input: '{"Path":"keep.ts"}' }],
    };
    const stepResult = {
      index: 11,
      type: "GENERIC",
      status: "DONE",
      toolCallId: "tc-keep",
      text: "kept output payload",
      toolCalls: [],
    };
    setup(
      [
        {
          conversationId: "child-refresh",
          role: "Watcher",
          prompt: "Stream work",
          truncated: false,
          status: "running",
          steps: [
            {
              index: 1,
              type: "PLANNER_RESPONSE",
              status: "DONE",
              text: "Early step",
              toolCalls: [],
            },
            stepCall,
            stepResult,
          ],
        },
      ],
      () => {
        queryState.data = {
          children: [
            {
              conversationId: "child-refresh",
              role: "Watcher",
              prompt: "Stream work",
              truncated: true,
              status: "completed",
              steps: [
                stepCall,
                stepResult,
                {
                  index: 12,
                  type: "PLANNER_RESPONSE",
                  status: "DONE",
                  text: "Final summary",
                  toolCalls: [],
                },
              ],
            },
          ],
        };
      },
    );

    await using _screen = await render(
      <NativeChildWorkDialog environmentId={ENV_ID} threadId={THREAD_ID} />,
    );
    await openDialog();
    await userEvent.click(page.getByRole("button", { name: "Read 1 file" }));
    await userEvent.click(page.getByRole("button", { name: /read_file · keep\.ts/ }));
    await expect.element(page.getByText("kept output payload")).toBeVisible();

    await userEvent.click(page.getByRole("button", { name: "Refresh" }));
    await expect.element(page.getByText("Final summary")).toBeVisible();
    await expect.element(page.getByText("Earlier steps are not shown.")).toBeVisible();
    await expect.element(page.getByText("kept output payload")).toBeVisible();
  });

  it("shows missing transcript, truncated, and error notices, and Escape only closes image preview", async () => {
    setup([
      {
        conversationId: "child-missing",
        role: "Missing Child",
        prompt: "No log yet",
        truncated: false,
        status: "unknown",
        steps: null,
      },
      {
        conversationId: "child-media",
        role: "Diagram Child",
        prompt: "Render report",
        truncated: true,
        status: "completed",
        steps: [
          {
            index: 1,
            type: "ERROR_MESSAGE",
            status: "ERROR",
            text: "Rate limited",
            error: "Rate limited",
            textTruncated: true,
            toolCalls: [],
          },
          {
            index: 2,
            type: "PLANNER_RESPONSE",
            status: "DONE",
            text: "![preview-shot](/preview.png)",
            toolCalls: [],
          },
        ],
      },
    ]);

    await using _screen = await render(
      <HostImageUrlContext value={() => PIXEL_DATA_URL}>
        <NativeChildWorkDialog environmentId={ENV_ID} threadId={THREAD_ID} />
      </HostImageUrlContext>,
    );
    await openDialog();

    await expect.element(page.getByText("No transcript yet.")).toBeVisible();
    await expect.element(page.getByText("Earlier steps are not shown.")).toBeVisible();
    await expect.element(page.getByText("Rate limited")).toBeVisible();
    await expect.element(page.getByText("Output truncated")).toBeVisible();

    const image = page.getByRole("button", { name: /preview-shot/ });
    await expect.element(image).toBeVisible();
    await userEvent.click(image);
    await expect
      .element(page.getByRole("button", { name: "Back, close image preview" }))
      .toBeVisible();

    await userEvent.keyboard("{Escape}");
    await expect
      .element(page.getByRole("button", { name: "Back, close image preview" }))
      .not.toBeInTheDocument();
    await expect.element(page.getByRole("dialog", { name: "Subagent work" })).toBeVisible();
  });
});
