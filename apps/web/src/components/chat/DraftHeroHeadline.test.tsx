import { scopedProjectKey, scopeProjectRef } from "@coop-code/client-runtime/environment";
import type { EnvironmentProject } from "@coop-code/client-runtime/state/shell";
import { EnvironmentId, ProjectId, ThreadId } from "@coop-code/contracts";
import type { ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { FOLDERLESS_DRAFT_PROJECT_ID, folderlessDraftProjectRef } from "~/lib/folderlessDraft";

const ENV_PRIMARY = EnvironmentId.make("env-primary");
const ENV_REMOTE = EnvironmentId.make("env-remote");
const PROJECT_ALPHA = ProjectId.make("project-alpha");
const PROJECT_BETA = ProjectId.make("project-beta");

const mocks = vi.hoisted(() => ({
  projects: [] as EnvironmentProject[],
  primaryEnvironmentId: "env-primary" as string | null,
  scratchRootByEnv: new Map<string, string | null>([["env-primary", "/scratch"]]),
  nativeCanPick: false,
  nativePickedProject: null as EnvironmentProject | null,
  openCommandPalette: vi.fn(),
  openProjectDraft: vi.fn(async () => null),
}));

vi.mock("gt-react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("gt-react")>();
  return {
    ...actual,
    T: ({ children }: { readonly children?: ReactNode }) => children ?? null,
    useGT: () => (text: string) => text,
    useMessages: () => (text: string) => text,
  };
});
vi.mock("@effect/atom-react", () => ({ useAtomValue: () => [] }));
vi.mock("@tanstack/react-router", () => ({
  useRouter: () => ({ state: { location: { href: "/draft/draft-1" } } }),
}));
vi.mock("~/commandPaletteBus", () => ({
  openCommandPalette: mocks.openCommandPalette,
}));
vi.mock("~/hooks/useHandleNewThread", () => ({
  useNewThreadHandler: () => mocks.openProjectDraft,
}));
vi.mock("~/hooks/useOrderWhileOpen", () => ({
  useOrderWhileOpen: <T,>(items: readonly T[]) => items,
}));
vi.mock("~/hooks/useProjectGroupUpdate", () => ({
  useProjectPin: () => ({ canPinProjectGroup: () => false, toggleProjectGroupPin: vi.fn() }),
}));
vi.mock("~/hooks/useSettings", () => ({
  useClientSettings: () => ({ projectGrouping: "cwd" }),
}));
vi.mock("~/lib/seedDraftModelSelection", () => ({ seedDraftModelSelection: vi.fn() }));
vi.mock("~/state/entities", () => ({
  useProjects: () => mocks.projects,
  readProject: () => null,
}));
vi.mock("~/state/environments", () => ({
  useEnvironments: () => ({ environments: [] }),
  usePrimaryEnvironmentId: () => mocks.primaryEnvironmentId,
}));
vi.mock("~/hooks/useScratchProject", () => ({
  useScratchProject: () => ({
    scratchWorkspaceRootFor: (envId: string | null) =>
      envId ? (mocks.scratchRootByEnv.get(envId) ?? null) : null,
    scratchEnvironmentId: (fallback: string | null) => {
      if (mocks.primaryEnvironmentId && mocks.scratchRootByEnv.get(mocks.primaryEnvironmentId)) {
        return mocks.primaryEnvironmentId;
      }
      if (fallback && mocks.scratchRootByEnv.get(fallback)) return fallback;
      const offering = [...mocks.scratchRootByEnv.entries()].filter(([, root]) => root !== null);
      return offering.length === 1 ? (offering[0]?.[0] ?? null) : null;
    },
  }),
}));
vi.mock("../CommandPaletteLookups", () => ({
  useSortedProjectGroups: () =>
    mocks.projects.map((project) => ({
      projectKey: `${project.environmentId}:${project.workspaceRoot}`,
      displayName: project.title,
      archived: project.archivedAt != null,
      pinned: false,
      memberProjectRefs: [scopeProjectRef(project.environmentId, project.id)],
      memberProjects: [project],
    })),
}));
vi.mock("./useDraftFolderPicker", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./useDraftFolderPicker")>();
  return {
    ...actual,
    useDraftFolderPicker: () => ({
      canPick: mocks.nativeCanPick,
      pick: async () => mocks.nativePickedProject,
    }),
  };
});

import { DraftEnvironmentPicker } from "./DraftEnvironmentPicker";
import { DraftHeroHeadline } from "./DraftHeroHeadline";
import { selectDraftProject } from "./useDraftFolderPicker";
import { moveDraftToFolderless, resolveFolderlessTargetEnvironmentId } from "./useFolderlessDraft";

function makeProject(
  id: ProjectId,
  title: string,
  environmentId: EnvironmentId = ENV_PRIMARY,
): EnvironmentProject {
  return {
    id,
    environmentId,
    title,
    workspaceRoot: `/workspace/${title}`,
    defaultModelSelection: null,
    scripts: [],
    createdAt: "2026-01-01T00:00:00.000Z",
    updatedAt: "2026-01-01T00:00:00.000Z",
  };
}

function resetStore(draftId: DraftId) {
  useComposerDraftStore.getState().clearDraftThread(draftId);
  useComposerDraftStore.getState().clearComposerContent(draftId);
}

beforeEach(() => {
  mocks.projects = [];
  mocks.primaryEnvironmentId = ENV_PRIMARY;
  mocks.scratchRootByEnv = new Map([[ENV_PRIMARY, "/scratch"]]);
  mocks.nativeCanPick = false;
  mocks.nativePickedProject = null;
  mocks.openCommandPalette.mockClear();
  mocks.openProjectDraft.mockClear();
});

describe("useFolderlessDraft helpers", () => {
  it("resolves preferred scratch environment first, then falls back cleanly", () => {
    const roots = new Map<string, string | null>([
      [ENV_PRIMARY, "/primary-scratch"],
      [ENV_REMOTE, "/remote-scratch"],
    ]);
    const scratchWorkspaceRootFor = (envId: EnvironmentId | null) =>
      envId ? (roots.get(envId) ?? null) : null;
    const scratchEnvironmentId = (fallback: EnvironmentId | null) =>
      roots.get(ENV_PRIMARY) ? ENV_PRIMARY : fallback && roots.get(fallback) ? fallback : null;

    expect(
      resolveFolderlessTargetEnvironmentId({
        preferredEnvironmentId: ENV_REMOTE,
        primaryEnvironmentId: ENV_PRIMARY,
        scratchWorkspaceRootFor,
        scratchEnvironmentId,
      }),
    ).toBe(ENV_REMOTE);

    roots.set(ENV_REMOTE, null);
    expect(
      resolveFolderlessTargetEnvironmentId({
        preferredEnvironmentId: ENV_REMOTE,
        primaryEnvironmentId: ENV_PRIMARY,
        scratchWorkspaceRootFor,
        scratchEnvironmentId,
      }),
    ).toBe(ENV_PRIMARY);

    roots.set(ENV_PRIMARY, null);
    expect(
      resolveFolderlessTargetEnvironmentId({
        preferredEnvironmentId: null,
        primaryEnvironmentId: ENV_PRIMARY,
        scratchWorkspaceRootFor,
        scratchEnvironmentId,
      }),
    ).toBeNull();
  });

  it("migrates an invalid-project local draft to folderless while keeping draftId, text, and attachments", () => {
    const draftId = DraftId.make("draft-migrate-invalid");
    const threadId = ThreadId.make("thread-migrate-invalid");
    const store = useComposerDraftStore.getState();
    resetStore(draftId);

    store.setProjectDraftThreadId(scopeProjectRef(ENV_PRIMARY, PROJECT_ALPHA), draftId, {
      threadId,
      envMode: "worktree",
      branch: "feature/stale",
      worktreePath: "/tmp/stale-wt",
      startFromOrigin: true,
    });
    store.setPrompt(draftId, "Keep prompt text");
    store.addImages(draftId, [
      {
        type: "image",
        id: "img-1",
        name: "shot.png",
        mimeType: "image/png",
        sizeBytes: 128,
        previewUrl: "blob:shot",
        file: new File(["png"], "shot.png", { type: "image/png" }),
      },
    ]);
    store.addFiles(draftId, [
      {
        type: "file",
        id: "file-1",
        name: "notes.md",
        mimeType: "text/markdown",
        sizeBytes: 64,
        file: new File(["hello"], "notes.md", { type: "text/markdown" }),
      },
    ]);

    expect(moveDraftToFolderless(draftId, ENV_PRIMARY)).toBe(true);

    const migrated = useComposerDraftStore.getState().getDraftSession(draftId);
    expect(migrated).toMatchObject({
      threadId,
      environmentId: ENV_PRIMARY,
      projectId: FOLDERLESS_DRAFT_PROJECT_ID,
      envMode: "local",
      branch: null,
      worktreePath: null,
      startFromOrigin: false,
      environmentSelection: "manual",
      loadBalancedEnvironmentId: null,
    });
    expect(
      useComposerDraftStore
        .getState()
        .getDraftSessionByLogicalProjectKey(
          scopedProjectKey(folderlessDraftProjectRef(ENV_PRIMARY)),
        )?.draftId,
    ).toBe(draftId);
    const draft = useComposerDraftStore.getState().getComposerDraft(draftId);
    expect(draft?.prompt).toBe("Keep prompt text");
    expect(draft?.images).toHaveLength(1);
    expect(draft?.files).toHaveLength(1);
    resetStore(draftId);
  });

  it("supports clearing folder without an active session and skips promoted drafts", () => {
    const draftId = DraftId.make("draft-no-active");
    resetStore(draftId);

    expect(moveDraftToFolderless(draftId, ENV_PRIMARY)).toBe(true);
    expect(useComposerDraftStore.getState().getDraftSession(draftId)).toMatchObject({
      environmentId: ENV_PRIMARY,
      projectId: FOLDERLESS_DRAFT_PROJECT_ID,
      envMode: "local",
    });
    expect(
      useComposerDraftStore
        .getState()
        .getDraftSessionByLogicalProjectKey(
          scopedProjectKey(folderlessDraftProjectRef(ENV_PRIMARY)),
        )?.draftId,
    ).toBe(draftId);

    useComposerDraftStore.getState().markDraftThreadPromoting(draftId, {
      environmentId: ENV_PRIMARY,
      threadId: ThreadId.make("t-1"),
    });
    expect(moveDraftToFolderless(draftId, ENV_REMOTE)).toBe(false);
    resetStore(draftId);
  });
});

describe("DraftHeroHeadline", () => {
  it("renders 0-project fallback trigger with data-draft-project-trigger and Choose a folder aria-label", () => {
    const draftId = DraftId.make("draft-zero-projects");
    const heroHtml = renderToStaticMarkup(
      <DraftHeroHeadline draftId={draftId} activeProjectRef={null} activeProjectTitle={null} />,
    );
    expect(heroHtml).toContain('data-draft-project-trigger=""');
    expect(heroHtml).toContain('aria-label="Choose a folder"');
    expect(heroHtml).toContain("or start without a project");

    const footerHtml = renderToStaticMarkup(
      <DraftHeroHeadline
        footer
        draftId={draftId}
        activeProjectRef={null}
        activeProjectTitle={null}
      />,
    );
    expect(footerHtml).toContain('data-draft-project-trigger=""');
    expect(footerHtml).toContain('aria-label="Choose a folder"');
  });

  it("hides start-without-project when no scratch environment exists or draft is already folderless", () => {
    const draftId = DraftId.make("draft-visibility");
    mocks.scratchRootByEnv = new Map([[ENV_PRIMARY, null]]);
    const noScratchHtml = renderToStaticMarkup(
      <DraftHeroHeadline draftId={draftId} activeProjectRef={null} activeProjectTitle={null} />,
    );
    expect(noScratchHtml).not.toContain("or start without a project");

    mocks.scratchRootByEnv = new Map([[ENV_PRIMARY, "/scratch"]]);
    const folderlessHtml = renderToStaticMarkup(
      <DraftHeroHeadline
        draftId={draftId}
        activeProjectRef={scopeProjectRef(ENV_PRIMARY, FOLDERLESS_DRAFT_PROJECT_ID)}
        activeProjectTitle={null}
      />,
    );
    expect(folderlessHtml).not.toContain("or start without a project");
    expect(folderlessHtml).toContain("No folder");
  });

  it("preserves typed draft text when choosing a folder from top or bottom pickers", () => {
    const draftId = DraftId.make("draft-preserve-text");
    const alpha = makeProject(PROJECT_ALPHA, "alpha");
    const beta = makeProject(PROJECT_BETA, "beta");
    mocks.projects = [alpha, beta];
    const store = useComposerDraftStore.getState();
    resetStore(draftId);

    store.setProjectDraftThreadId(
      scopeProjectRef(ENV_PRIMARY, FOLDERLESS_DRAFT_PROJECT_ID),
      draftId,
    );
    store.setPrompt(draftId, "Preserve this prompt");

    // Top picker switches from folderless to alpha while keeping typed prompt.
    const topHtml = renderToStaticMarkup(
      <DraftHeroHeadline
        draftId={draftId}
        activeProjectRef={scopeProjectRef(ENV_PRIMARY, FOLDERLESS_DRAFT_PROJECT_ID)}
        activeProjectTitle={null}
      />,
    );
    expect(topHtml).toContain("No folder");
    selectDraftProject(
      draftId,
      scopeProjectRef(ENV_PRIMARY, alpha.id),
      `${ENV_PRIMARY}:${alpha.workspaceRoot}`,
      mocks.openProjectDraft,
    );
    expect(useComposerDraftStore.getState().getDraftSession(draftId)?.projectId).toBe(alpha.id);
    expect(useComposerDraftStore.getState().getComposerDraft(draftId)?.prompt).toBe(
      "Preserve this prompt",
    );

    // Bottom footer picker switches from alpha to beta while still keeping typed prompt.
    const bottomHtml = renderToStaticMarkup(
      <DraftHeroHeadline
        footer
        draftId={draftId}
        activeProjectRef={scopeProjectRef(ENV_PRIMARY, alpha.id)}
        activeProjectTitle={alpha.title}
      />,
    );
    expect(bottomHtml).toContain("alpha");
    selectDraftProject(
      draftId,
      scopeProjectRef(ENV_PRIMARY, beta.id),
      `${ENV_PRIMARY}:${beta.workspaceRoot}`,
      mocks.openProjectDraft,
    );
    expect(useComposerDraftStore.getState().getDraftSession(draftId)?.projectId).toBe(beta.id);
    expect(useComposerDraftStore.getState().getComposerDraft(draftId)?.prompt).toBe(
      "Preserve this prompt",
    );
    expect(mocks.openProjectDraft).not.toHaveBeenCalled();
    resetStore(draftId);
  });
});

describe("DraftEnvironmentPicker card styling", () => {
  const basePicker = {
    label: "This computer",
    machine: "desktop" as const,
    value: ENV_PRIMARY,
    options: [
      {
        environmentId: ENV_PRIMARY,
        projectId: null,
        label: "This computer",
        isPrimary: true,
        machine: "desktop" as const,
      },
    ],
    onChange: vi.fn(),
    onAuto: undefined,
    installedDistros: [],
    canMaintain: false,
    starting: false,
    error: null,
    discover: vi.fn(),
    cancelStart: vi.fn(),
    enable: vi.fn(),
  };

  it("uses compact sm-pill classes without w-full, justify-start, or ml-auto in both card branches", () => {
    const unavailableHtml = renderToStaticMarkup(
      <DraftEnvironmentPicker picker={{ ...basePicker, available: false }} card />,
    );
    expect(unavailableHtml).toContain("rounded-full");
    expect(unavailableHtml).not.toContain("w-full");
    expect(unavailableHtml).not.toContain("justify-start");

    const availableHtml = renderToStaticMarkup(
      <DraftEnvironmentPicker picker={{ ...basePicker, available: true }} card />,
    );
    expect(availableHtml).toContain("rounded-full");
    expect(availableHtml).not.toContain("w-full");
    expect(availableHtml).not.toContain("justify-start");
    expect(availableHtml).not.toContain("ml-auto");
  });
});
