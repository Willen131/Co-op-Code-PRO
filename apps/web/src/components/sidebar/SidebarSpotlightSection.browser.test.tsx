import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { render } from "../../../test/render";
import { syncDocumentVisibleAnimationState } from "../../lib/visibleAnimation";
import "../../index.css";
import "./sidebarFusion.css";
import { SidebarFusionThreadRow } from "./SidebarFusionThreadRow";
import { SidebarSpotlightSection } from "./SidebarSpotlightSection";
import type { SidebarThreadViewModel, ThreadLiveAttention } from "./threadSidebarFusion.types";

const ENV_ID = EnvironmentId.make("sidebar-attention-env");

function makeViewModel(
  id: string,
  liveState: ThreadLiveAttention,
  overrides: Partial<SidebarThreadViewModel> = {},
): SidebarThreadViewModel {
  return {
    id,
    threadRef: scopeThreadRef(ENV_ID, ThreadId.make(id)),
    rawTitle: `Thread ${id}`,
    cleanTitle: `Thread ${id}`,
    folderId: "folder-1",
    folderName: "Workspace",
    liveState,
    isArchived: false,
    isPinned: false,
    updatedAt: 1_000,
    relativeTimeText: "1m",
    ...overrides,
  };
}

it("renders four distinct attention states in Spotlight and gates pulsing dots via visibleAnimation", async () => {
  syncDocumentVisibleAnimationState();
  const threads = [
    makeViewModel("t-approval", "approval", { hasPendingRuntimeRequest: true }),
    makeViewModel("t-input", "input", { hasPendingRuntimeRequest: true }),
    makeViewModel("t-request", "request", { hasPendingRuntimeRequest: false }),
    makeViewModel("t-limited", "limited", { hasPendingRuntimeRequest: false }),
  ];

  await using screen = await render(
    <div data-testid="spotlight-host">
      <SidebarSpotlightSection
        threads={threads}
        forkRowKeys={new Set()}
        jumpLabels={null}
        onStartRename={vi.fn()}
        renamingThreadKey={null}
        renderEditingRow={() => null}
        activeThreadId={null}
        onSelectThread={vi.fn()}
        onContextMenu={vi.fn()}
      />
    </div>,
  );

  const host = screen.getByTestId("spotlight-host").element();
  expect(host.querySelector('[data-sidebar-spotlight-pill="approval"]')?.textContent).toBe(
    "Needs approval",
  );
  expect(host.querySelector('[data-sidebar-spotlight-pill="input"]')?.textContent).toBe(
    "Needs input",
  );
  expect(host.querySelector('[data-sidebar-spotlight-pill="request"]')?.textContent).toBe(
    "Guest request",
  );
  expect(host.querySelector('[data-sidebar-spotlight-pill="limited"]')?.textContent).toBe(
    "Usage limited",
  );

  const pulsingDots = host.querySelectorAll<HTMLElement>("[data-sidebar-fusion-pulse]");
  expect(pulsingDots).toHaveLength(3);
  await vi.waitFor(() => {
    for (const dot of pulsingDots) {
      expect(getComputedStyle(dot).animationPlayState).toBe("running");
    }
  });

  using visibility = vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  document.dispatchEvent(new Event("visibilitychange"));
  for (const dot of pulsingDots) {
    expect(getComputedStyle(dot).animationPlayState).toBe("paused");
  }
  visibility.mockReturnValue("visible");
  document.dispatchEvent(new Event("visibilitychange"));
  for (const dot of pulsingDots) {
    expect(getComputedStyle(dot).animationPlayState).toBe("running");
  }

  const limitedDot = host.querySelector<HTMLElement>('[data-sidebar-spotlight-dot="limited"]');
  expect(limitedDot).not.toBeNull();
  expect(limitedDot?.hasAttribute("data-sidebar-fusion-pulse")).toBe(false);
});

it("renders four-way pills on SidebarFusionThreadRow without overwriting input as approval", async () => {
  const rows = [
    makeViewModel("r-approval", "approval", { hasPendingRuntimeRequest: true }),
    makeViewModel("r-input", "input", { hasPendingRuntimeRequest: true }),
    makeViewModel("r-request", "request", { hasPendingRuntimeRequest: false }),
    makeViewModel("r-limited", "limited", { hasPendingRuntimeRequest: false }),
  ];

  await using screen = await render(
    <div data-testid="rows-host">
      {rows.map((thread) => (
        <SidebarFusionThreadRow
          key={thread.id}
          thread={thread}
          isFork={false}
          layoutMode="status_stream"
          jumpLabel={undefined}
          onStartRename={vi.fn()}
          isActive={false}
          isRenaming={false}
          renamingTitle=""
          onSelect={vi.fn()}
          onToggleArchive={vi.fn()}
          onContextMenu={vi.fn()}
          onMoreClick={vi.fn()}
          onCommitRename={vi.fn()}
          onCancelRename={vi.fn()}
        />
      ))}
    </div>,
  );

  const host = screen.getByTestId("rows-host").element();
  expect(host.querySelector('[data-sidebar-fusion-pill="approval"]')?.textContent).toBe(
    "Needs approval",
  );
  expect(host.querySelector('[data-sidebar-fusion-pill="input"]')?.textContent).toBe("Needs input");
  expect(host.querySelector('[data-sidebar-fusion-pill="request"]')?.textContent).toBe(
    "Guest request",
  );
  expect(host.querySelector('[data-sidebar-fusion-pill="limited"]')?.textContent).toBe(
    "Usage limited",
  );
  expect(host.querySelector('[data-sidebar-fusion-status="input"]')).not.toBeNull();
});

it("keeps SpotlightThreadCard and SidebarFusionThreadRow consistent for running/idle pending requests by kind", async () => {
  const threads = [
    makeViewModel("run-approval", "running", {
      hasPendingRuntimeRequest: true,
      pendingRuntimeRequestKind: "command",
    }),
    makeViewModel("run-async-input", "running", {
      hasPendingRuntimeRequest: true,
      pendingRuntimeRequestKind: "user_input",
    }),
    makeViewModel("idle-approval", "idle", {
      hasPendingRuntimeRequest: true,
    }),
    makeViewModel("idle-async-input", "idle", {
      hasPendingRuntimeRequest: true,
      pendingRuntimeRequestKind: "user_input",
    }),
  ];

  await using screen = await render(
    <div data-testid="consistency-host">
      <div data-testid="spotlight-part">
        <SidebarSpotlightSection
          threads={threads}
          forkRowKeys={new Set()}
          jumpLabels={null}
          onStartRename={vi.fn()}
          renamingThreadKey={null}
          renderEditingRow={() => null}
          activeThreadId={null}
          onSelectThread={vi.fn()}
          onContextMenu={vi.fn()}
        />
      </div>
      <div data-testid="rows-part">
        {threads.map((thread) => (
          <SidebarFusionThreadRow
            key={thread.id}
            thread={thread}
            isFork={false}
            layoutMode="status_stream"
            jumpLabel={undefined}
            onStartRename={vi.fn()}
            isActive={false}
            isRenaming={false}
            renamingTitle=""
            onSelect={vi.fn()}
            onToggleArchive={vi.fn()}
            onContextMenu={vi.fn()}
            onMoreClick={vi.fn()}
            onCommitRename={vi.fn()}
            onCancelRename={vi.fn()}
          />
        ))}
      </div>
    </div>,
  );

  const spotlight = screen.getByTestId("spotlight-part").element();
  const rows = screen.getByTestId("rows-part").element();

  for (const [id, expectedState, expectedLabel] of [
    ["run-approval", "approval", "Needs approval"],
    ["run-async-input", "input", "Needs input"],
    ["idle-approval", "approval", "Needs approval"],
    ["idle-async-input", "input", "Needs input"],
  ] as const) {
    const card = spotlight.querySelector(`[data-sidebar-row="${id}"]`);
    const row = rows.querySelector(`[data-sidebar-row="${id}"]`);
    expect(
      card?.querySelector(`[data-sidebar-spotlight-pill="${expectedState}"]`)?.textContent,
    ).toBe(expectedLabel);
    expect(card?.querySelector(`[data-sidebar-spotlight-dot="${expectedState}"]`)).not.toBeNull();
    expect(row?.querySelector(`[data-sidebar-fusion-pill="${expectedState}"]`)?.textContent).toBe(
      expectedLabel,
    );
    expect(row?.querySelector(`[data-sidebar-fusion-status="${expectedState}"]`)).not.toBeNull();
  }
});
