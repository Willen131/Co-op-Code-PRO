import type { ContextWindowSnapshot } from "@coop-code/client-runtime/state/context-window";
import {
  EnvironmentId,
  ProjectId,
  ThreadId,
  type ScopedThreadRef,
  type ThreadPullRequestLink,
} from "@coop-code/contracts";
import { AsyncResult, Atom } from "effect/reactivity";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

const SCRATCH_ROOT = "/home/user/.coop-code/scratch";

const state = vi.hoisted(() => ({
  workspaceRoot: "",
  folder: "",
  pullRequests: [] as unknown[],
  configLoaded: true,
}));

vi.mock(import("~/state/entities"), async (importOriginal) => ({
  ...(await importOriginal()),
  useProject: ((ref: unknown) =>
    ref === null
      ? null
      : {
          id: "project",
          environmentId: "environment",
          title: state.workspaceRoot === SCRATCH_ROOT ? "No project" : "plain",
          workspaceRoot: state.workspaceRoot,
          scripts: [],
        }) as never,
  useProjects: (() => []) as never,
  useQuietThreadShell: ((ref: unknown) =>
    ref === null
      ? null
      : {
          id: "thread",
          environmentId: "environment",
          projectId: "project",
          worktreePath: state.folder,
          branch: null,
          pullRequests: state.pullRequests,
        }) as never,
  useServerConfigs: (() =>
    new Map(
      state.configLoaded
        ? [
            [
              EnvironmentId.make("environment"),
              {
                scratchWorkspaceRoot: SCRATCH_ROOT,
                environment: { capabilities: { pullRequests: true } },
              },
            ],
          ]
        : [],
    )) as never,
}));
// Neither folder is a repository, which is what the server reports for both.
vi.mock(import("~/state/vcs"), async (importOriginal) => {
  const actual = await importOriginal();
  const notARepo = Atom.make(
    AsyncResult.success({
      isRepo: false,
      hasPrimaryRemote: false,
      isDefaultRef: false,
      refName: null,
      hasWorkingTreeChanges: false,
      workingTree: { files: [], insertions: 0, deletions: 0 },
      hasUpstream: false,
      aheadCount: 0,
      behindCount: 0,
      aheadOfDefaultCount: 0,
      pr: null,
    }),
  );
  return {
    ...actual,
    vcsEnvironment: { ...actual.vcsEnvironment, status: (() => notARepo) as never },
  };
});

import { render } from "../../../test/render";
import * as clipboard from "~/hooks/useCopyToClipboard";
import { useRightPanelStore } from "../../rightPanelStore";
import { PopoverCreateHandle } from "../ui/popover";
import { ChatCanvasContext } from "./ChatCanvasContext";
import { resolveChatCanvasLayout } from "./chatCanvasLayout";
import { ThreadDetailsPanel } from "./ThreadDetailsPanel";
import type { ThreadDetailsUsageInput } from "./ThreadDetailsUsage";

vi.mock(import("~/hooks/useCopyToClipboard"), { spy: true });

const threadRef: ScopedThreadRef = {
  environmentId: EnvironmentId.make("environment"),
  threadId: ThreadId.make("thread"),
};
const container = { width: 1200, height: 800 };
const placement = { x: 880, y: 0, right: 0, width: 320, height: 400 } as const;
const linkedPullRequest: ThreadPullRequestLink = {
  host: "github.com",
  repository: "example/coop",
  number: 27513,
  url: "https://github.com/example/coop/pull/27513",
  source: "manual",
  linkedAt: "2026-10-30T00:00:00.000Z",
  snapshot: null,
  stack: null,
};
const contextWindowSnapshot: ContextWindowSnapshot = {
  usedTokens: 49_600,
  totalProcessedTokens: null,
  maxTokens: 1_000_000,
  inputTokens: null,
  cachedInputTokens: null,
  outputTokens: null,
  reasoningOutputTokens: null,
  lastUsedTokens: null,
  lastInputTokens: null,
  lastCachedInputTokens: null,
  lastOutputTokens: null,
  lastReasoningOutputTokens: null,
  toolUses: null,
  durationMs: null,
  compactsAutomatically: null,
  autoCompactThreshold: null,
  autoCompactThresholdSource: null,
  cost: null,
  remainingTokens: 950_400,
  usedPercentage: 5,
  remainingPercentage: 95,
  updatedAt: "2026-12-08T00:00:00.000Z",
};

function setup(input: {
  workspaceRoot: string;
  folder: string;
  pullRequests?: ThreadPullRequestLink[];
  configLoaded?: boolean;
}) {
  state.configLoaded = input.configLoaded ?? true;
  state.workspaceRoot = input.workspaceRoot;
  state.folder = input.folder;
  state.pullRequests = input.pullRequests ?? [];
  useRightPanelStore.setState({ threadPanelVisibilityByThreadKey: {} });
  useRightPanelStore.getState().setThreadPanelOpen(threadRef, "inline", true);
  const anchor = document.createElement("div");
  document.body.append(anchor);
  return {
    anchor: { current: anchor },
    handle: PopoverCreateHandle(),
    [Symbol.dispose]: () => anchor.remove(),
  };
}

function Panel({
  fixture,
  usage,
}: {
  fixture: ReturnType<typeof setup>;
  usage?: Partial<ThreadDetailsUsageInput>;
}) {
  const noop = () => {};
  const scriptResult = async () => ({ ok: true }) as never;
  return (
    <ChatCanvasContext
      value={{
        container,
        lane: { padding: 48, minChatWidth: 640 },
        layout: resolveChatCanvasLayout({ container, preview: null }),
        previewKey: null,
        registerTimeline: noop,
        measureDetailsCard: noop,
        detailsCardTopInset: 0,
        preferredDetailsCard: placement,
        detailsCardPlacement: placement,
      }}
    >
      <ThreadDetailsPanel
        anchor={fixture.anchor}
        handle={fixture.handle}
        environmentId={threadRef.environmentId}
        threadId={threadRef.threadId}
        projectId={ProjectId.make("project")}
        composerDraftTarget={threadRef}
        worktreePath={state.folder}
        isServerThread
        activeProjectName={state.workspaceRoot === SCRATCH_ROOT ? "No project" : "plain"}
        activeProjectScripts={undefined}
        preferredScriptId={null}
        keybindings={[]}
        availableEditors={[]}
        showOpenInPicker={false}
        openInShortcutEnabled={false}
        gitCwd={state.folder}
        workspaceMutationId={null}
        isGitRepo={false}
        envLocked
        availableEnvironments={[]}
        onEnvModeChange={noop}
        envMode="local"
        startFromOrigin={false}
        onStartFromOriginChange={noop}
        onComposerFocusRequest={noop}
        onRunProjectScript={noop}
        onAddProjectScript={scriptResult}
        onUpdateProjectScript={scriptResult}
        onDeleteProjectScript={scriptResult}
        usage={(usage ?? {}) as never}
      />
    </ChatCanvasContext>
  );
}

it("offers no git controls in a No project thread, but shows its linked pull request", async () => {
  using fixture = setup({
    workspaceRoot: SCRATCH_ROOT,
    folder: `${SCRATCH_ROOT}/thread`,
    pullRequests: [linkedPullRequest],
  });
  await using _screen = await render(<Panel fixture={fixture} />);
  await expect.element(page.getByText("#27513")).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Initialize Git" }))
    .not.toBeInTheDocument();
});

it("shows a linked pull request in a folder that is not a git repository", async () => {
  using fixture = setup({
    workspaceRoot: "/work/plain",
    folder: "/work/plain",
    pullRequests: [linkedPullRequest],
  });
  await using _screen = await render(<Panel fixture={fixture} />);
  const environment = page.getByRole("region", { name: "Environment" });
  await expect
    .element(environment.getByRole("button", { name: "Folder actions for plain" }))
    .toHaveAttribute("aria-description", "/work/plain");
  await expect.element(page.getByText("#27513")).toBeVisible();
  await expect.element(page.getByRole("button", { name: "Initialize Git" })).toBeVisible();
});

it("opens the folder menu and copies the session's worktree path", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/worktrees/topic" });
  await using _screen = await render(<Panel fixture={fixture} />);
  using copy = vi.spyOn(clipboard, "writeTextToClipboard").mockResolvedValue(true);
  await page.getByRole("button", { name: "Folder actions for topic" }).click();
  await expect.element(page.getByRole("menu")).toBeVisible();
  await page.getByRole("menuitem", { name: "Copy path" }).click();
  expect(copy).toHaveBeenCalledWith("/work/worktrees/topic", expect.anything());
});

it("offers no Initialize Git before the server config says where No project lives", async () => {
  using fixture = setup({
    workspaceRoot: SCRATCH_ROOT,
    folder: `${SCRATCH_ROOT}/thread`,
    configLoaded: false,
  });
  await using _screen = await render(<Panel fixture={fixture} />);
  await expect.element(page.getByRole("region", { name: "Environment" })).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Initialize Git" }))
    .not.toBeInTheDocument();
});

it("shows preset context cap budget and model window caption when tagged with coop:max-tokens", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: contextWindowSnapshot,
        threadTags: ["coop:max-tokens:128000"],
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("39% used")).toBeVisible();
  await expect.element(contextSection.getByText("49.6K / 128K")).toBeVisible();
  await expect.element(contextSection.getByText("78.4K")).toBeVisible();
  await expect.element(contextSection.getByText("Preset cap 128K · Model window 1M")).toBeVisible();
});

it("keeps model window budget when no preset context cap is set", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: contextWindowSnapshot,
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("5% used")).toBeVisible();
  await expect.element(contextSection.getByText("49.6K / 1M")).toBeVisible();
  await expect.element(contextSection.getByText(/Preset cap/)).not.toBeInTheDocument();
});

it("measures remaining context against observed auto-compact without buffer or duplicate countdown", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: {
          ...contextWindowSnapshot,
          maxTokens: 1_048_576,
          autoCompactThreshold: 521_500,
          autoCompactThresholdSource: "observed",
        },
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("10% used")).toBeVisible();
  await expect.element(contextSection.getByText("49.6K / 521.5K")).toBeVisible();
  await expect.element(contextSection.getByLabelText("Used: 49600 tokens (10%)")).toBeVisible();
  await expect
    .element(contextSection.getByLabelText("Available before auto-compact: 471900 tokens (90%)"))
    .toBeVisible();
  await expect.element(contextSection.getByText("Auto-compaction buffer")).not.toBeInTheDocument();
  await expect.element(contextSection.getByText(/until auto-compaction/i)).not.toBeInTheDocument();
  await expect
    .element(
      contextSection.getByText("Counted against observed auto-compact 521.5K · Model window 1M"),
    )
    .toBeVisible();
});

it("shows 100% used, 0 available, and overshoot notice when usage reaches auto-compact", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: {
          ...contextWindowSnapshot,
          usedTokens: 530_000,
          maxTokens: 1_048_576,
          autoCompactThreshold: 521_500,
          autoCompactThresholdSource: "observed",
        },
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("100% used")).toBeVisible();
  await expect.element(contextSection.getByText("530K / 521.5K")).toBeVisible();
  await expect
    .element(contextSection.getByLabelText("Available before auto-compact: 0 tokens (0%)"))
    .toBeVisible();
  await expect
    .element(contextSection.getByText("Reached estimated auto-compact threshold"))
    .toBeVisible();
});

it("shows preset cap and nominal model window alongside observed auto-compact", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: {
          ...contextWindowSnapshot,
          maxTokens: 1_048_576,
          autoCompactThreshold: 96_000,
          autoCompactThresholdSource: "observed",
        },
        threadTags: ["coop:max-tokens:128000"],
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("52% used")).toBeVisible();
  await expect.element(contextSection.getByText("49.6K / 96K")).toBeVisible();
  await expect
    .element(
      contextSection.getByText(
        "Counted against observed auto-compact 96K · Preset cap 128K · Model window 1M",
      ),
    )
    .toBeVisible();
  await expect.element(contextSection.getByText(/Model window 128K/)).not.toBeInTheDocument();
});

it("keeps auto-compact caption and compacted header while post-compaction usage is pending", async () => {
  using fixture = setup({ workspaceRoot: "/work/plain", folder: "/work/plain" });
  await using _screen = await render(
    <Panel
      fixture={fixture}
      usage={{
        providerInstanceId: null,
        providers: [],
        sources: [],
        contextWindow: null,
        postCompactionPending: {
          status: "compacted_pending",
          maxTokens: 1_048_576,
          beforeTokenCount: 521_500,
          compactedAt: "2026-12-08T00:00:00.000Z",
          autoCompactThreshold: 521_500,
          autoCompactThresholdSource: "observed",
          compactsAutomatically: true,
        },
      }}
    />,
  );
  const contextSection = page.getByRole("region", { name: "Context" });
  await expect.element(contextSection.getByText("Compacted", { exact: true })).toBeVisible();
  await expect.element(contextSection.getByText("Compacted / 521.5K")).toBeVisible();
  await expect
    .element(contextSection.getByText("Context usage updates after the next reply."))
    .toBeVisible();
  await expect
    .element(
      contextSection.getByText("Counted against observed auto-compact 521.5K · Model window 1M"),
    )
    .toBeVisible();
});
