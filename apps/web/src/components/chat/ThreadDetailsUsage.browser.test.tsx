import {
  CheckpointId,
  CheckpointRef,
  CheckpointScopeId,
  EnvironmentId,
  MessageId,
  NodeId,
  ThreadId,
} from "@coop-code/contracts";
import { resolvePathLinkTarget } from "@coop-code/shared/fileLinks";
import { expect, it } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import { selectThreadRightPanelState, useRightPanelStore } from "../../rightPanelStore";
import { makeThreadProjectionFixture } from "../../test-fixtures";
import { resolveFilePreviewPath } from "../files/filePreviewMode";
import { ThreadDetailsContext, type ThreadDetailsUsageInput } from "./ThreadDetailsUsage";

const environmentId = EnvironmentId.make("test");
const threadRef = { environmentId, threadId: ThreadId.make("feature") };
const base = makeThreadProjectionFixture();

function scope(id: string, cwd: string, ref = threadRef) {
  return {
    id: CheckpointScopeId.make(id),
    threadId: ref.threadId,
    runId: null,
    nodeId: NodeId.make("node"),
    parentScopeId: null,
    providerThreadId: null,
    kind: "root_run" as const,
    ordinalWithinParent: 0,
    advancesAppRunCount: true,
    cwd,
    createdAt: base.updatedAt,
  };
}

function details(paths: string[], ref = threadRef): ThreadDetailsUsageInput {
  return {
    providerInstanceId: null,
    providers: [],
    sources: [],
    contextWindow: null,
    threadRef: ref,
    workspaceRoot: "/main/app",
    gitCwd: "/feature/app",
    repositoryRoot: "/feature",
    projection: {
      ...base,
      thread: { ...base.thread, id: ref.threadId },
      checkpointScopes: [scope("scope", "/feature", ref)],
      messages: [
        {
          id: MessageId.make("reply"),
          threadId: ref.threadId,
          createdBy: "agent",
          creationSource: "provider",
          nodeId: null,
          runId: null,
          role: "assistant",
          text: "[notes](docs/notes.md)",
          attachments: [],
          streaming: false,
          createdAt: base.updatedAt,
          updatedAt: base.updatedAt,
        },
      ],
      checkpoints: [
        {
          id: CheckpointId.make("change"),
          threadId: ref.threadId,
          scopeId: CheckpointScopeId.make("scope"),
          runId: null,
          nodeId: NodeId.make("node"),
          parentCheckpointId: null,
          ordinalWithinScope: 1,
          appRunOrdinal: null,
          ref: CheckpointRef.make("refs/coop/checkpoints/change"),
          status: "ready",
          capturedAt: base.updatedAt,
          files: paths.map((path) => ({
            path,
            kind: path.endsWith("gone.ts") ? "deleted" : "modified",
            additions: 0,
            deletions: 1,
          })),
        },
      ],
    },
  };
}

it("opens checkpoint paths in the active worktree and leaves deleted files inert", async () => {
  const previous = useRightPanelStore.getState();
  using _store = { [Symbol.dispose]: () => useRightPanelStore.setState(previous, true) };
  const activeFile = () =>
    selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, threadRef)
      .activeSurfaceId;
  await using _screen = await render(
    <ThreadDetailsContext
      usage={null}
      details={details(["app/src/main.ts", "shared/icon.png", "app/gone.ts", "app/~/a.ts"])}
    />,
  );
  await page.getByText("main.ts").click();
  expect(activeFile()).toBe("file:src/main.ts");
  await page.getByText("a.ts", { exact: true }).click();
  expect(activeFile()).toBe("file:/feature/app/~/a.ts");
  await page.getByText("icon.png").click();
  expect(activeFile()).toBe("file:/feature/shared/icon.png");
  await page.getByText("gone.ts").click();
  expect(activeFile()).toBe("file:/feature/shared/icon.png");
  expect(page.getByText("gone.ts").element().closest("button")).toBeNull();
});

it("opens historical and current namesakes at distinct preview paths after switching worktrees", async () => {
  const previous = useRightPanelStore.getState();
  using _store = { [Symbol.dispose]: () => useRightPanelStore.setState(previous, true) };
  const path = "中文 目录/a.ts";
  const input = details([path]);
  const projection = input.projection!;
  const original = projection.checkpoints[0]!;
  const a = scope("scope", "/A");
  const b = scope("second", "/B");
  const first = {
    ...input,
    gitCwd: a.cwd,
    workspaceRoot: a.cwd,
    repositoryRoot: a.cwd,
    projection: { ...projection, checkpointScopes: [a] },
  };
  await using screen = await render(<ThreadDetailsContext usage={null} details={first} />);
  await expect.element(page.getByText("a.ts", { exact: true })).toBeVisible();
  const second = {
    ...first,
    gitCwd: b.cwd,
    workspaceRoot: b.cwd,
    repositoryRoot: b.cwd,
    projection: {
      ...projection,
      checkpointScopes: [a, b],
      checkpoints: [
        original,
        {
          ...original,
          id: CheckpointId.make("second"),
          scopeId: b.id,
          files: [{ ...original.files[0]!, additions: 7 }],
        },
      ],
    },
  };
  await screen.rerender(<ThreadDetailsContext usage={null} details={second} />);
  const previewPath = () => {
    const panel = selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, threadRef);
    const surface = panel.surfaces.find((entry) => entry.id === panel.activeSurfaceId);
    if (surface?.kind !== "file") return null;
    const target = resolveFilePreviewPath(surface.relativePath, b.cwd);
    return target && resolvePathLinkTarget(target, b.cwd);
  };
  await page.getByText("A/中文 目录", { exact: true }).click();
  expect(previewPath()).toBe("/A/" + path);
  await page.getByText("中文 目录", { exact: true }).click();
  expect(previewPath()).toBe("/B/" + path);
});

it("collapses expanded output lists when switching threads", async () => {
  const paths = Array.from({ length: 9 }, (_, index) => `app/file-${index}.ts`);
  await using screen = await render(<ThreadDetailsContext usage={null} details={details(paths)} />);
  const expand = page.getByRole("button", { name: "Show all (9)" });
  await expand.click();
  await expect.element(page.getByRole("button", { name: "Show less" })).toBeVisible();
  await page.getByText("Referenced").click();
  await screen.rerender(<ThreadDetailsContext usage={null} details={details(paths)} />);
  expect(screen.container.querySelector("details")?.open).toBe(true);
  expect(page.getByRole("button", { name: "Show less" }).element()).toBeVisible();
  await screen.rerender(
    <ThreadDetailsContext
      usage={null}
      details={details(paths, { environmentId, threadId: ThreadId.make("next") })}
    />,
  );
  expect(expand.element()).toBeVisible();
  expect(screen.container.querySelector("details")?.open).toBe(false);
});
