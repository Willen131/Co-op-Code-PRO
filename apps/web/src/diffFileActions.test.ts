import { scopeThreadRef } from "@coop-code/client-runtime/environment";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import { beforeEach, describe, expect, it, vi } from "vite-plus/test";

import { openDiffFilePrimaryAction, resolveDiffPathForWorkspace } from "./diffFileActions";
import { selectThreadRightPanelState, useRightPanelStore } from "./rightPanelStore";

const THREAD_REF = scopeThreadRef(
  EnvironmentId.make("environment-local"),
  ThreadId.make("thread-1"),
);

describe("openDiffFilePrimaryAction", () => {
  beforeEach(() => {
    useRightPanelStore.setState({ byThreadKey: {}, threadPanelVisibilityByThreadKey: {} });
  });

  it("opens repository-relative diff files from a nested project", () => {
    const openInEditor = vi.fn();

    openDiffFilePrimaryAction({
      threadRef: THREAD_REF,
      filePath: "frontend/Dockerfile",
      activeCwd: "/repo/frontend",
      repositoryRoot: "/repo",
      openInEditor,
    });

    expect(
      selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_REF),
    ).toMatchObject({
      isOpen: true,
      activeSurfaceId: "file:Dockerfile",
    });
    expect(openInEditor).not.toHaveBeenCalled();
  });

  it("preserves repository-relative paths in a separate worktree", () => {
    expect(
      resolveDiffPathForWorkspace({
        filePath: "frontend/Dockerfile",
        workspaceRoot: "/worktrees/feature",
        repositoryRoot: "/repo",
      }),
    ).toBe("frontend/Dockerfile");
  });

  it.each([
    {
      filePath: "Frontend/src\\index.ts",
      workspaceRoot: "C:\\repo\\frontend",
      repositoryRoot: "C:\\repo",
      expected: "src/index.ts",
    },
    {
      filePath: "Frontend\\src\\index.ts",
      workspaceRoot: "C:\\repo\\frontend",
      repositoryRoot: "C:\\repo",
      expected: "src/index.ts",
    },
    {
      filePath: "frontend/back\\slash.txt",
      workspaceRoot: "/repo/frontend",
      repositoryRoot: "/repo",
      expected: "back\\slash.txt",
    },
    {
      filePath: "back/slash/a.ts",
      workspaceRoot: "/repo/back\\slash",
      repositoryRoot: "/repo",
      expected: null,
    },
  ])(
    "resolves $filePath in $workspaceRoot",
    ({ filePath, workspaceRoot, repositoryRoot, expected }) => {
      expect(resolveDiffPathForWorkspace({ filePath, workspaceRoot, repositoryRoot })).toBe(
        expected,
      );
    },
  );

  // regression: #6174 opening diff files broke for repositories at a filesystem root
  it.each([
    { workspaceRoot: "/frontend", repositoryRoot: "/" },
    { workspaceRoot: "C:\\frontend", repositoryRoot: "C:\\" },
  ])("handles filesystem roots: $repositoryRoot", ({ workspaceRoot, repositoryRoot }) => {
    expect(
      resolveDiffPathForWorkspace({
        filePath: "frontend/index.ts",
        workspaceRoot,
        repositoryRoot,
      }),
    ).toBe("index.ts");
  });

  it.each([
    {
      filePath: "/repo/frontend/src/index.ts",
      workspaceRoot: "/repo/frontend",
      expected: "src/index.ts",
    },
    { filePath: "c:\\Repo\\src\\index.ts", workspaceRoot: "C:\\repo", expected: "src/index.ts" },
  ])(
    "opens absolute diff paths inside the workspace: $filePath",
    ({ filePath, workspaceRoot, expected }) => {
      expect(
        resolveDiffPathForWorkspace({ filePath, workspaceRoot, repositoryRoot: workspaceRoot }),
      ).toBe(expected);
    },
  );

  it.each([
    ["backend/server.ts", "/repo/frontend", "/repo", "/repo/backend/server.ts"],
    ["/repo/backend/server.ts", "/repo/frontend", "/repo", "/repo/backend/server.ts"],
    ["frontend2/app.ts", "/repo/frontend", "/repo", "/repo/frontend2/app.ts"],
    ["backend\\logo.png", "C:\\repo\\frontend", "C:\\repo", "C:\\repo\\backend\\logo.png"],
  ])(
    "previews a sibling in the same repository by absolute path: %s",
    (filePath, activeCwd, repositoryRoot, target) => {
      const openInEditor = vi.fn();
      openDiffFilePrimaryAction({
        threadRef: THREAD_REF,
        filePath,
        activeCwd,
        repositoryRoot,
        openInEditor,
      });
      expect(
        selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_REF),
      ).toMatchObject({ isOpen: true, activeSurfaceId: `file:${target}` });
      expect(openInEditor).not.toHaveBeenCalled();
    },
  );

  it.each([
    "frontend",
    "frontend/../secret.ts",
    "frontend/..\\secret.ts",
    "C:secret.ts",
    "./C:/secret.ts",
    "~/secret.ts",
    "/repo2/backend/server.ts",
    "/repo/../secret.ts",
    "../secret.ts",
    "/repo/frontend/../backend/server.ts",
    "/repo/frontend",
    "/etc/passwd",
  ])("does not open a directory, traversal or out-of-repository diff path: %s", (filePath) => {
    const openInEditor = vi.fn();

    openDiffFilePrimaryAction({
      threadRef: THREAD_REF,
      filePath,
      activeCwd: "/repo/frontend",
      repositoryRoot: "/repo",
      openInEditor,
    });

    expect(
      selectThreadRightPanelState(useRightPanelStore.getState().byThreadKey, THREAD_REF),
    ).toMatchObject({ isOpen: false });
    expect(openInEditor).not.toHaveBeenCalled();
  });
});
