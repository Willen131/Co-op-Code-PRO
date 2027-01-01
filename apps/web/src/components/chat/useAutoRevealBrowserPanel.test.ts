import { scopeThreadRef, scopedThreadKey } from "@coop-code/client-runtime/environment";
import { EnvironmentId, RunId, THREAD_TAG_SILENT_ON_PASS, ThreadId } from "@coop-code/contracts";
import { describe, expect, it } from "vite-plus/test";

import { selectBrowserPaneDismissedForRun, useRightPanelStore } from "../../rightPanelStore";
import {
  resolveAutoRevealBrowserPanelDecision,
  type AutoRevealBrowserPanelDecisionInput,
  type AutoRevealBrowserToolItem,
} from "./useAutoRevealBrowserPanel";

const THREAD_REF = scopeThreadRef(EnvironmentId.make("env-1"), ThreadId.make("thread-1"));
const THREAD_KEY = scopedThreadKey(THREAD_REF);
const RUN_1 = RunId.make("run-1");
const RUN_2 = RunId.make("run-2");

function makeToolItem(
  overrides: Partial<AutoRevealBrowserToolItem> = {},
): AutoRevealBrowserToolItem {
  return {
    id: "item-1",
    runId: RUN_1,
    type: "dynamic_tool",
    status: "running",
    toolName: "preview_open",
    input: { url: "http://localhost:3000" },
    ...overrides,
  };
}

function makeInput(
  overrides: Partial<AutoRevealBrowserPanelDecisionInput> = {},
): AutoRevealBrowserPanelDecisionInput {
  return {
    embedded: false,
    threadKey: THREAD_KEY,
    threadTags: undefined,
    browserAvailable: true,
    canOperatePreview: true,
    previewPanelOpen: false,
    activeRunId: RUN_1,
    dismissedForRun: false,
    activeTabId: null,
    turnItems: [makeToolItem()],
    triggeredKeys: new Set<string>(),
    ...overrides,
  };
}

describe("resolveAutoRevealBrowserPanelDecision", () => {
  it("opens or creates a browser surface for direct preview_open and preview_navigate calls", () => {
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          activeTabId: null,
          turnItems: [makeToolItem({ id: "open-1", toolName: "preview_open", status: "pending" })],
        }),
      ),
    ).toEqual({
      kind: "create-browser-surface",
      itemId: "open-1",
      dedupKey: `${THREAD_KEY}:${RUN_1}:open-1`,
    });

    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          activeTabId: "tab-42",
          turnItems: [
            makeToolItem({
              id: "nav-1",
              toolName: "mcp__coop-code__preview_navigate",
              status: "running",
            }),
          ],
        }),
      ),
    ).toEqual({
      kind: "open-browser",
      tabId: "tab-42",
      itemId: "nav-1",
      dedupKey: `${THREAD_KEY}:${RUN_1}:nav-1`,
    });
  });

  it("reveals for coop_tool_call forwarded browser tools and ignores coop_tool_help", () => {
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          activeTabId: "tab-9",
          turnItems: [
            makeToolItem({
              id: "gw-1",
              toolName: "coop_tool_call",
              input: { tool: "preview_navigate", args: { url: "http://localhost:5173" } },
            }),
          ],
        }),
      ),
    ).toEqual({
      kind: "open-browser",
      tabId: "tab-9",
      itemId: "gw-1",
      dedupKey: `${THREAD_KEY}:${RUN_1}:gw-1`,
    });

    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          turnItems: [
            makeToolItem({
              id: "help-1",
              toolName: "coop_tool_help",
              input: { group: "browser" },
            }),
          ],
        }),
      ),
    ).toBeNull();
  });

  it("skips when preview panel is already open or the item was already triggered", () => {
    expect(resolveAutoRevealBrowserPanelDecision(makeInput({ previewPanelOpen: true }))).toBeNull();
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          triggeredKeys: new Set([`${THREAD_KEY}:${RUN_1}:item-1`]),
        }),
      ),
    ).toBeNull();
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          turnItems: [makeToolItem({ status: "completed" })],
        }),
      ),
    ).toBeNull();
  });

  it("skips silentOnPass background threads, embedded panes, and unavailable browsers", () => {
    expect(
      resolveAutoRevealBrowserPanelDecision(makeInput({ threadTags: [THREAD_TAG_SILENT_ON_PASS] })),
    ).toBeNull();
    expect(resolveAutoRevealBrowserPanelDecision(makeInput({ embedded: true }))).toBeNull();
    expect(
      resolveAutoRevealBrowserPanelDecision(makeInput({ browserAvailable: false })),
    ).toBeNull();
    expect(
      resolveAutoRevealBrowserPanelDecision(makeInput({ canOperatePreview: false })),
    ).toBeNull();
  });

  it("respects manual dismissal during the current run and resumes on the next run", () => {
    useRightPanelStore.setState({ dismissedBrowserPaneRunIdByThreadKey: {} });
    const store = useRightPanelStore.getState();

    expect(store.isBrowserPaneDismissedForRun(THREAD_REF, RUN_1)).toBe(false);
    store.dismissBrowserPaneForRun(THREAD_REF, RUN_1);
    expect(useRightPanelStore.getState().isBrowserPaneDismissedForRun(THREAD_REF, RUN_1)).toBe(
      true,
    );

    const dismissedInRun1 = selectBrowserPaneDismissedForRun(
      useRightPanelStore.getState().dismissedBrowserPaneRunIdByThreadKey,
      THREAD_REF,
      RUN_1,
    );
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          activeRunId: RUN_1,
          dismissedForRun: dismissedInRun1,
          turnItems: [makeToolItem({ id: "item-2", runId: RUN_1, toolName: "preview_click" })],
        }),
      ),
    ).toBeNull();

    const dismissedInRun2 = selectBrowserPaneDismissedForRun(
      useRightPanelStore.getState().dismissedBrowserPaneRunIdByThreadKey,
      THREAD_REF,
      RUN_2,
    );
    expect(dismissedInRun2).toBe(false);
    expect(
      resolveAutoRevealBrowserPanelDecision(
        makeInput({
          activeRunId: RUN_2,
          dismissedForRun: dismissedInRun2,
          activeTabId: "tab-next",
          turnItems: [makeToolItem({ id: "item-3", runId: RUN_2, toolName: "preview_navigate" })],
        }),
      ),
    ).toEqual({
      kind: "open-browser",
      tabId: "tab-next",
      itemId: "item-3",
      dedupKey: `${THREAD_KEY}:${RUN_2}:item-3`,
    });
  });
});
