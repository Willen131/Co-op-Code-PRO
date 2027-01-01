import { DEFAULT_THEMES, preloadHighlighter } from "@pierre/diffs";
import {
  EnvironmentId,
  MOBILE_FILES_PATH,
  ProjectReadFileError,
  ThreadId,
  type ProjectReadFileResult,
} from "@coop-code/contracts";
import { AsyncResult } from "effect/reactivity";
import { StrictMode, type ReactNode } from "react";
import { describe, expect, it, vi } from "vite-plus/test";
import { userEvent } from "vite-plus/test/browser";
import { act, fakeTimers, render, stubGlobal } from "../../../test/render";
import appCss from "~/index.css?inline";
import { isMacPlatform } from "~/lib/utils";
import {
  createWorkspaceFocusController,
  startWorkspaceFocus,
  workspaceAreaProps,
} from "~/lib/workspaceFocus";

const state = vi.hoisted(() => ({
  mobile: false,
  primary: false,
  environmentLabel: null as string | null,
  read: vi.fn(),
  asset: vi.fn(),
  file: null as ProjectReadFileResult | null,
  filePending: false,
  fileIsFile: true,
  fileIsNotFile: false,
  readError: null as ProjectReadFileError | null,
  optimistic: null as ProjectReadFileResult | null,
  writeFile: vi.fn(),
  assetUrl: { _tag: "Loading" } as import("~/assets/assetUrls").AssetUrlState,
  mintUrl: vi.fn<() => Promise<string | null>>(),
  browserAssetMints: 0,
  openedBrowserUrls: [] as string[],
  lastBrowserProps: null as {
    cwd: string;
    selectedPath: string | null;
    hostFolder?: boolean;
  } | null,
  lastBreadcrumbsProps: null as {
    relativePath: string;
    trail: string;
    onNavigateFolder: (path: string) => void;
  } | null,
}));

vi.mock(import("@coop-code/client-runtime/state/runtime"), async (original) => ({
  ...(await original()),
  runAtomCommand: ((_registry: unknown, _command: unknown, request: unknown) =>
    state.writeFile(request)) as never,
}));
vi.mock(import("~/state/session"), async (original) => ({
  ...(await original()),
  readEnvironmentScope: () => true,
  useEnvironmentScope: () => true,
}));
vi.mock(import("~/state/filesystem"), async (original) => ({
  ...(await original()),
  useFilesystemReadAccess: () => ({
    canReadFiles: !state.mobile,
    mobileAccess: state.mobile,
    isPending: false,
    error: null,
  }),
}));
vi.mock(import("~/state/use-atom-command"), async (original) => ({
  ...(await original()),
  useAtomCommand: (() => state.writeFile) as never,
}));
vi.mock(import("~/state/server"), async (original) => {
  const actual = await original();
  const { Atom } = await import("effect/reactivity");
  const noConfig = Atom.make(null);
  return {
    ...actual,
    serverEnvironment: { ...actual.serverEnvironment, configValueAtom: (() => noConfig) as never },
  };
});
vi.mock(import("~/remoteOpen"), async (original) => ({
  ...(await original()),
  useRemoteOpenState: () => ({ mode: "local-exec" }) as never,
  useRemoteOpenResolution: () => ({ state: { mode: "local-exec" }, isResolved: true }) as never,
}));
vi.mock(import("~/hooks/useTheme"), async (original) => ({
  ...(await original()),
  useTheme: () => ({ resolvedTheme: "dark" }) as never,
}));
vi.mock(import("~/hooks/useWorkspaceMutationRefresh"), () => ({
  useWorkspaceMutationRefresh: vi.fn(),
}));
vi.mock(import("~/assets/assetUrls"), async (original) => ({
  ...(await original()),
  useAssetUrlRefresh: () => state.mintUrl,
  useAssetUrlState: (environmentId, resource) => {
    state.asset(environmentId, resource);
    return state.assetUrl;
  },
}));
vi.mock(import("~/browser/previewRuntime"), async (original) => ({
  ...(await original()),
  usePreviewAvailable: () => true,
}));
vi.mock(import("~/state/environments"), async (original) => ({
  ...(await original()),
  usePrimaryEnvironmentId: () => (state.primary ? environmentId : null),
  useEnvironment: () =>
    (state.environmentLabel ? { label: state.environmentLabel } : null) as never,
  useEnvironmentHttpBaseUrl: () => "http://environment.test",
}));
vi.mock(import("~/state/assets"), async (original) => {
  const actual = await original();
  const { Atom } = await import("effect/reactivity");
  const Effect = await import("effect/Effect");
  // Like the real query family, a minted URL stays cached until the atom is refreshed.
  const createUrl = Atom.family((_key: string) =>
    Atom.make(
      Effect.sync(() => ({
        relativeUrl: `/api/assets/mint-${++state.browserAssetMints}/page.html`,
        expiresAt: Number.MAX_SAFE_INTEGER,
      })),
    ).pipe(Atom.keepAlive),
  );
  return {
    ...actual,
    assetEnvironment: {
      ...actual.assetEnvironment,
      createUrl: ((target: { input: { resource: { path: string } } }) =>
        createUrl(target.input.resource.path)) as never,
    },
  };
});
vi.mock(import("~/browser/openFileInPreview"), async (original) => {
  const actual = await original();
  return {
    ...actual,
    openFileInPreview: (async (input: Parameters<typeof actual.openFileInPreview>[0]) => {
      const result = await input.createAssetUrl({
        environmentId: input.threadRef.environmentId,
        input: {
          resource: {
            _tag: "workspace-file",
            threadId: input.threadRef.threadId,
            path: input.filePath,
          },
        },
      });
      if (result._tag === "Success") state.openedBrowserUrls.push(result.value.relativeUrl);
      return AsyncResult.success(undefined);
    }) as never,
  };
});
// The Word engine compiles a large WebAssembly bundle; these tests only need the URL it loads.
vi.mock(import("./OfficeFilePreview"), () => ({
  OfficeFilePreview: ({ src }: { src: string }) => <div data-testid="office-preview">{src}</div>,
}));
vi.mock(import("./FileBreadcrumbs"), () => ({
  FileBreadcrumbs: (props: Parameters<typeof import("./FileBreadcrumbs").FileBreadcrumbs>[0]) => {
    state.lastBreadcrumbsProps = {
      relativePath: props.relativePath,
      trail: props.trail,
      onNavigateFolder: props.onNavigateFolder,
    };
    return <></>;
  },
}));
vi.mock(import("./FileBrowserPanel"), () => ({
  default: (props: Parameters<typeof import("./FileBrowserPanel").default>[0]) => {
    state.lastBrowserProps = {
      cwd: props.cwd,
      selectedPath: props.selectedPath,
      ...(props.hostFolder !== undefined ? { hostFolder: props.hostFolder } : {}),
    };
    return (
      <div
        role="tree"
        data-browser-cwd={props.cwd}
        data-host-folder={String(Boolean(props.hostFolder))}
      >
        <button type="button" role="treeitem" data-item-path="src/">
          src
        </button>
        <button type="button" role="treeitem" data-item-path="server.ts">
          server.ts
        </button>
      </div>
    );
  },
}));
vi.mock(import("../DiffWorkerPoolProvider"), () => ({
  DiffWorkerPoolProvider: ({ children }: { children?: ReactNode }) => <>{children}</>,
}));
vi.mock(import("./projectFilesQueryState"), async (original) => ({
  ...(await original()),
  useProjectFileQuery: (environmentId, cwd, relativePath, enabled) => {
    if (enabled) state.read(environmentId, cwd, relativePath);
    return {
      data: state.file,
      error: null,
      isPending: state.filePending,
      readError: state.readError,
      isNotFile: state.fileIsNotFile,
      isFile: state.fileIsFile,
      refresh: vi.fn(),
    };
  },
  getOptimisticProjectFileQueryData: () => state.optimistic,
  getUnsavedProjectFileQueryData: () => null,
  setProjectFileQueryData: (
    _environmentId: EnvironmentId,
    _cwd: string,
    relativePath: string,
    contents: string,
  ) => {
    state.optimistic = { relativePath, contents, truncated: false, byteLength: contents.length };
  },
  confirmProjectFileQueryData: () => true,
}));

import FilePreviewPanel, { resolveMobileFileLinkTarget } from "./FilePreviewPanel";

const environmentId = EnvironmentId.make("markdown-preview-test");
const threadRef = { environmentId, threadId: ThreadId.make("thread") };
function setup() {
  const keys = ["coop.fileExplorerOpen", "coop.renderMarkdown"];
  const previous = keys.map((key) => localStorage.getItem(key));
  localStorage.setItem(keys[0]!, "false");
  localStorage.setItem(keys[1]!, "true");
  state.file = null;
  state.read.mockClear();
  state.asset.mockClear();
  state.filePending = false;
  state.fileIsFile = true;
  state.fileIsNotFile = false;
  state.readError = null;
  state.optimistic = null;
  state.assetUrl = { _tag: "Loading" };
  state.openedBrowserUrls = [];
  state.lastBrowserProps = null;
  state.lastBreadcrumbsProps = null;
  let mints = 0;
  state.mintUrl.mockReset().mockImplementation(async () => `/assets/report.docx?mint=${++mints}`);
  state.writeFile.mockReset().mockResolvedValue(AsyncResult.success(undefined));
  return {
    [Symbol.dispose]() {
      state.mobile = false;
      state.primary = false;
      state.environmentLabel = null;
      for (const [index, key] of keys.entries()) {
        const value = previous[index];
        if (value == null) localStorage.removeItem(key);
        else localStorage.setItem(key, value);
      }
    },
  };
}

function markdownPreview(truncated: boolean, contents = "- [ ] Keep the rest of this file\n") {
  state.file = {
    relativePath: "tasks.md",
    contents,
    byteLength: truncated ? 1_200_000 : contents.length,
    truncated,
  };
  return filePreview("tasks.md");
}

function filePreview(
  relativePath: string,
  workspaceMutationId: string | null = null,
  revealLine: number | null = null,
) {
  return (
    <FilePreviewPanel
      environmentId={environmentId}
      cwd="/workspace"
      projectName="Project"
      relativePath={relativePath}
      threadRef={threadRef}
      composerDraftTarget={threadRef}
      keybindings={[]}
      availableEditors={[]}
      openInShortcutEnabled={false}
      revealLine={revealLine}
      revealRequestId={0}
      onOpenFile={vi.fn()}
      onNavigateFolder={vi.fn()}
      folderTrail={undefined}
      onPendingChange={vi.fn()}
      selectedFilePending={false}
      workspaceMutationId={workspaceMutationId}
    />
  );
}

function documentPreview(workspaceMutationId: string, fileRevision: string) {
  state.file = null;
  state.assetUrl = {
    _tag: "Success",
    url: "/assets/report.docx",
    expiresAt: Number.MAX_SAFE_INTEGER,
    fileRevision,
  };
  return filePreview("report.docx", workspaceMutationId);
}

function deepActiveElement() {
  let active = document.activeElement;
  while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
  return active;
}

it("keeps a desktop primary file on the project reader and never sends it to the phone endpoint", async () => {
  using _settings = setup();
  state.primary = true;
  const fetchFile = vi.fn();
  using _http = stubGlobal("fetch", fetchFile);
  await using screen = await render(markdownPreview(false, "Desktop content"));
  await expect.element(screen.getByText("Desktop content")).toBeVisible();
  expect(state.read).toHaveBeenCalledWith(environmentId, "/workspace", "tasks.md");
  expect(fetchFile).not.toHaveBeenCalled();
});

it("does not forward a secondary environment path to the paired primary and explains SSH/WSL clearly", async () => {
  using _settings = setup();
  state.mobile = true;
  const fetchFile = vi.fn();
  using _http = stubGlobal("fetch", fetchFile);
  await using screen = await render(filePreview("secret.txt"));
  await expect
    .element(
      screen.getByText(
        "Mobile file preview is only available for the paired primary desktop, not secondary environments such as SSH or WSL.",
      ),
    )
    .toBeVisible();
  expect(state.read).not.toHaveBeenCalled();
  expect(fetchFile).not.toHaveBeenCalled();

  state.environmentLabel = "WSL · Ubuntu";
  await screen.rerender(filePreview("secret.txt"));
  await expect
    .element(
      screen.getByText(
        "Mobile file preview is only available for the paired primary desktop, not WSL · Ubuntu (such as SSH or WSL).",
      ),
    )
    .toBeVisible();
});

it("normalizes Windows slashes and drive/prefix casing with :line and #L12 before mobile locate", async () => {
  using _settings = setup();
  state.mobile = true;
  state.primary = true;
  expect(
    resolveMobileFileLinkTarget({
      absolutePath: "c:/users/alice/repo/src\\App.tsx#L12",
      cwd: "C:\\Users\\Alice\\Repo",
      revealLine: null,
    }),
  ).toEqual({ path: "C:\\Users\\Alice\\Repo\\src\\App.tsx", line: 12 });

  const locatedPaths: string[] = [];
  using _http = stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    const request: { action: string; path: string } = JSON.parse(String(init.body));
    if (request.action === "locate") {
      locatedPaths.push(request.path);
      return Response.json({
        root: "C:\\Users\\Alice\\Repo",
        path: request.path.slice("C:\\Users\\Alice\\Repo\\".length).replaceAll("\\", "/"),
        directory: false,
      });
    }
    return new Response(Array.from({ length: 40 }, (_, i) => `win line ${i + 1}`).join("\n"));
  });

  const renderWin = (relativePath: string) => (
    <div style={{ height: 380, width: 360, display: "flex", flexDirection: "column" }}>
      <FilePreviewPanel
        environmentId={environmentId}
        cwd={"C:\\Users\\Alice\\Repo"}
        projectName="Repo"
        relativePath={relativePath}
        threadRef={threadRef}
        composerDraftTarget={threadRef}
        keybindings={[]}
        availableEditors={[]}
        openInShortcutEnabled={false}
        revealLine={null}
        revealRequestId={0}
        onOpenFile={vi.fn()}
        onNavigateFolder={vi.fn()}
        folderTrail={undefined}
        onPendingChange={vi.fn()}
        selectedFilePending={false}
        workspaceMutationId={null}
      />
    </div>
  );

  await using screen = await render(renderWin("c:/users/alice/repo/src/App.tsx:18:4"));
  await expect.element(screen.getByText("win line 18", { exact: true })).toBeVisible();
  expect(screen.container.querySelector("mark")?.getAttribute("data-line")).toBe("18");

  await screen.rerender(renderWin("c:\\users\\alice\\repo\\docs/guide.md#L12"));
  await expect.element(screen.getByText("win line 12", { exact: true })).toBeVisible();
  expect(screen.container.querySelector("mark")?.getAttribute("data-line")).toBe("12");
  expect(locatedPaths).toEqual([
    "C:\\Users\\Alice\\Repo\\src\\App.tsx",
    "C:\\Users\\Alice\\Repo\\docs\\guide.md",
  ]);
});

it("locates the mobile path without line suffixes and scrolls the requested source line into view", async () => {
  using _settings = setup();
  state.mobile = true;
  state.primary = true;
  const style = document.createElement("style");
  style.textContent = appCss;
  document.head.append(style);
  using _style = { [Symbol.dispose]: () => style.remove() };
  const paths: string[] = [];
  using _http = stubGlobal("fetch", async (url: string, init: RequestInit) => {
    expect(url).toBe(`http://environment.test${MOBILE_FILES_PATH}`);
    expect(init.credentials).toBe("same-origin");
    const request: { action: string; path: string } = JSON.parse(String(init.body));
    if (request.action === "locate") {
      paths.push(request.path);
      return Response.json({
        root: "/workspace",
        path: request.path.slice("/workspace/".length),
        directory: false,
      });
    }
    return new Response(Array.from({ length: 200 }, (_, i) => `line ${i + 1}`).join("\r\n"));
  });
  const panel = (path: string, line: number | null = null) => (
    <div style={{ height: 380, width: 360, display: "flex", flexDirection: "column" }}>
      {filePreview(path, null, line)}
    </div>
  );
  await using screen = await render(panel("src/test.ts:145:9"));
  await expect.element(screen.getByText("line 145", { exact: true })).toBeVisible();
  const marker = screen.container.querySelector("mark")!;
  expect(marker.getAttribute("data-line")).toBe("145");
  const scroller = marker.closest("pre")!.parentElement!;
  expect(scroller.scrollTop).toBeGreaterThan(0);
  expect(marker.getBoundingClientRect().top).toBeGreaterThanOrEqual(
    scroller.getBoundingClientRect().top,
  );
  expect(marker.getBoundingClientRect().bottom).toBeLessThanOrEqual(
    scroller.getBoundingClientRect().bottom,
  );
  await screen.rerender(panel("docs/file.md#L62"));
  await expect.element(screen.getByText("line 62", { exact: true })).toBeVisible();
  await screen.rerender(panel("src/config#prod.ts:30", 43));
  await expect.element(screen.getByText("line 43", { exact: true })).toBeVisible();
  expect(state.read).not.toHaveBeenCalled();
  expect(paths).toEqual([
    "/workspace/src/test.ts",
    "/workspace/docs/file.md",
    "/workspace/src/config#prod.ts",
  ]);
});

describe("source file focus", () => {
  it("hands panel focus to the file's editor, which owns mod+f", async () => {
    using _settings = setup();
    const style = document.createElement("style");
    style.textContent = appCss;
    document.head.append(style);
    using _style = { [Symbol.dispose]: () => style.remove() };
    await preloadHighlighter({ themes: Object.values(DEFAULT_THEMES), langs: ["typescript"] });
    const panel = () => (
      <div {...workspaceAreaProps("panel", 1, "Workspace panel")}>
        <div data-right-panel-surface-content>{filePreview("server.ts")}</div>
      </div>
    );
    const editorHasFocus = () => expect(deepActiveElement()?.matches("[data-content]")).toBe(true);

    await using screen = await render(panel());
    const focus = createWorkspaceFocusController(document);
    using _focus = { [Symbol.dispose]: focus.dispose };
    expect(focus.focus("panel")).toBe(true);
    state.file = {
      relativePath: "server.ts",
      contents: "const server = 1;\n",
      byteLength: 18,
      truncated: false,
    };
    await screen.rerender(panel());
    await vi.waitFor(editorHasFocus);
    await userEvent.keyboard("x");
    await vi.waitFor(() => expect(deepActiveElement()?.textContent).toContain("xconst server"));

    (deepActiveElement() as HTMLElement).blur();
    expect(focus.focus("panel", false)).toBe(true);
    await vi.waitFor(editorHasFocus);
    await userEvent.keyboard(
      isMacPlatform(navigator.platform) ? "{Meta>}f{/Meta}" : "{Control>}f{/Control}",
    );
    await vi.waitFor(() => expect(deepActiveElement()).toBeInstanceOf(HTMLInputElement));

    const findField = deepActiveElement() as HTMLInputElement;
    await userEvent.keyboard("server");
    findField.blur();
    expect(focus.focus("panel", false)).toBe(true);
    await vi.waitFor(editorHasFocus);
    const editor = deepActiveElement() as HTMLElement;
    await userEvent.keyboard("ab");
    await vi.waitFor(() => expect(editor.textContent).toContain("xabconst server"));
    expect(findField.value).toBe("server");
    editorHasFocus();
  });

  it("focuses the editor when a file row is clicked or activated with Enter", async () => {
    using _settings = setup();
    localStorage.setItem("coop.fileExplorerOpen", "true");
    const style = document.createElement("style");
    style.textContent = appCss;
    document.head.append(style);
    using _style = { [Symbol.dispose]: () => style.remove() };
    await preloadHighlighter({ themes: Object.values(DEFAULT_THEMES), langs: ["typescript"] });
    state.file = {
      relativePath: "server.ts",
      contents: "const server = 1;\n",
      byteLength: 18,
      truncated: false,
    };
    await using screen = await render(
      <div {...workspaceAreaProps("panel", 1, "Workspace panel")} style={{ width: 900 }}>
        <div data-right-panel-surface-content>{filePreview("server.ts")}</div>
      </div>,
    );
    using _focus = {
      [Symbol.dispose]: startWorkspaceFocus({ subscribe: () => () => {} } as never),
    };
    const editorHasFocus = () => expect(deepActiveElement()?.matches("[data-content]")).toBe(true);
    // The explorer measures its parent row; a wrapper without a box would cap it at the minimum.
    await expect
      .element(screen.getByRole("separator", { name: "Resize file explorer" }))
      .toHaveAttribute("aria-valuemax", "560");
    const folderRow = screen.getByRole("treeitem", { name: "src" });
    const fileRow = screen.getByRole("treeitem", { name: "server.ts" });

    (folderRow.element() as HTMLElement).focus();
    await userEvent.keyboard("{Enter}");
    expect(document.activeElement).toBe(folderRow.element());

    await userEvent.click(fileRow);
    await vi.waitFor(editorHasFocus);

    (fileRow.element() as HTMLElement).focus();
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(editorHasFocus);
  });
});

describe("source file scroll", () => {
  it("returns a file tab to where it was scrolled after another file was shown", async () => {
    using _settings = setup();
    const style = document.createElement("style");
    style.textContent = appCss;
    document.head.append(style);
    using _style = { [Symbol.dispose]: () => style.remove() };
    await preloadHighlighter({ themes: Object.values(DEFAULT_THEMES), langs: ["typescript"] });
    const sourceFile = (relativePath: string, lines: number) => {
      const contents = Array.from({ length: lines }, (_, i) => `const line${i} = ${i};`).join("\n");
      state.file = { relativePath, contents, byteLength: contents.length, truncated: false };
      // The app mounts under StrictMode, whose remount must not wipe the saved offset.
      return (
        <StrictMode>
          <div style={{ height: 400, display: "flex", flexDirection: "column" }}>
            {filePreview(relativePath)}
          </div>
        </StrictMode>
      );
    };
    const scroller = () => document.querySelector<HTMLElement>(".file-preview-virtualizer");

    await using screen = await render(sourceFile("a.ts", 2000));
    await vi.waitFor(() => expect(scroller()?.scrollHeight).toBeGreaterThan(5000));
    scroller()!.scrollTop = 4200;
    await vi.waitFor(() => expect(scroller()?.scrollTop).toBe(4200));

    await screen.rerender(sourceFile("b.ts", 1500));
    await vi.waitFor(() => expect(scroller()?.scrollTop).toBe(0));
    await screen.rerender(sourceFile("a.ts", 2000));

    await vi.waitFor(() => expect(scroller()?.scrollTop).toBe(4200));
  });
});

describe("repository siblings outside the active directory", () => {
  it("reads the absolute path from the registered cwd and disables Markdown writes", async () => {
    using _settings = setup();
    const path = "/shared/tasks.md";
    const contents = "- [ ] Review\n";
    state.file = { relativePath: path, contents, byteLength: contents.length, truncated: false };
    await using screen = await render(filePreview(path));
    expect(state.read).toHaveBeenLastCalledWith(environmentId, "/workspace", path);
    const checkbox = screen.container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(checkbox.disabled).toBe(true);
    await act(async () => checkbox.click());
    expect(state.optimistic).toBeNull();
    expect(state.writeFile).not.toHaveBeenCalled();
  });

  it.each(["logo.png", "guide.pdf", "clip.mp4", "sound.wav", "report.docx"])(
    "requests a thread media asset for %s after a binary read",
    async (name) => {
      using _settings = setup();
      const path = `/shared/${name}`;
      state.readError = new ProjectReadFileError({
        cwd: "/workspace",
        relativePath: path,
        failure: "binary_file",
      });
      await using _screen = await render(filePreview(path));
      expect(state.read).toHaveBeenLastCalledWith(environmentId, "/workspace", path);
      expect(state.asset).toHaveBeenCalledWith(environmentId, {
        _tag: "media-file",
        threadId: threadRef.threadId,
        path,
      });
    },
  );
});

describe("rendered Markdown task saves", () => {
  it("keeps a truncated read read-only without queuing a replacement", async () => {
    using _settings = setup();
    await using screen = await render(markdownPreview(true));
    using _timers = fakeTimers();
    const checkbox = screen.container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(checkbox).not.toBeNull();
    expect(checkbox.disabled).toBe(true);
    expect(checkbox.readOnly).toBe(true);
    await act(async () => checkbox.click());
    await vi.advanceTimersByTimeAsync(500);
    expect(checkbox.checked).toBe(false);
    expect(state.optimistic).toBeNull();
    expect(state.writeFile).not.toHaveBeenCalled();
  });

  it("still toggles and saves tasks from a complete read", async () => {
    using _settings = setup();
    await using screen = await render(markdownPreview(false));
    using _timers = fakeTimers();
    const checkbox = screen.container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(checkbox).not.toBeNull();
    expect(checkbox.disabled).toBe(false);
    await act(async () => checkbox.click());
    await vi.advanceTimersByTimeAsync(500);
    expect(state.writeFile).toHaveBeenCalledExactlyOnceWith({
      environmentId,
      input: {
        cwd: "/workspace",
        relativePath: "tasks.md",
        contents: "- [x] Keep the rest of this file\n",
      },
    });
  });
});

describe("workspace document previews", () => {
  it("keeps an unchanged document loaded when another workspace change lands", async () => {
    using _settings = setup();
    await using screen = await render(documentPreview("mutation-1", "revision-1"));
    const preview = screen.getByTestId("office-preview");
    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=1");
    const loaded = preview.element();

    await screen.rerender(documentPreview("mutation-2", "revision-1"));

    expect(state.mintUrl, "an unchanged document re-minted its URL").toHaveBeenCalledOnce();
    expect(screen.container.contains(loaded), "an unchanged document was remounted").toBe(true);
  });

  it("keeps an unchanged document mounted while its revision check reloads", async () => {
    using _settings = setup();
    await using screen = await render(documentPreview("mutation-1", "revision-1"));
    const preview = screen.getByTestId("office-preview");
    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=1");
    const loaded = preview.element();

    state.assetUrl = { _tag: "Loading" };
    await screen.rerender(filePreview("report.docx", "mutation-1"));
    await screen.rerender(documentPreview("mutation-1", "revision-1"));

    expect(
      state.mintUrl,
      "a reloading revision check re-minted the document URL",
    ).toHaveBeenCalledOnce();
    expect(
      screen.container.contains(loaded),
      "a reloading revision check remounted the document",
    ).toBe(true);
  });

  it("reloads the document when its URL can no longer be minted", async () => {
    using _settings = setup();
    await using screen = await render(documentPreview("mutation-1", "revision-1"));
    const preview = screen.getByTestId("office-preview");
    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=1");

    state.assetUrl = { _tag: "Failure" };
    await screen.rerender(filePreview("report.docx", "mutation-2"));

    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=2");
  });

  it("loads the new bytes when the document itself changes", async () => {
    using _settings = setup();
    await using screen = await render(documentPreview("mutation-1", "revision-1"));
    const preview = screen.getByTestId("office-preview");
    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=1");

    await screen.rerender(documentPreview("mutation-2", "revision-2"));

    await expect.element(preview).toHaveTextContent("/assets/report.docx?mint=2");
  });
});

describe("open file in preview browser", () => {
  it("mints a fresh asset URL on every click so the browser cannot reuse cached bytes", async () => {
    using _settings = setup();
    state.file = {
      relativePath: "page.html",
      contents: "<h1>page</h1>",
      byteLength: 13,
      truncated: false,
    };
    await using screen = await render(filePreview("page.html"));
    const button = screen.getByRole("button", { name: "Open file in preview browser" });

    await userEvent.click(button);
    await vi.waitFor(() => expect(state.openedBrowserUrls).toHaveLength(1));
    await userEvent.click(button);
    await vi.waitFor(() => expect(state.openedBrowserUrls).toHaveLength(2));

    expect(state.openedBrowserUrls[1], "the second click reused the first signed URL").not.toBe(
      state.openedBrowserUrls[0],
    );
  });
});

describe("rendered Markdown select all", () => {
  it("selects only the rendered file, including after a task toggle", async () => {
    using _settings = setup();
    await using screen = await render(
      <>
        <p>Transcript text from the chat thread.</p>
        {markdownPreview(false, "- [ ] Task item\n\nRendered file body.\n")}
      </>,
    );
    const expectFileOnlySelection = async () => {
      await userEvent.keyboard(
        isMacPlatform(navigator.platform) ? "{Meta>}a{/Meta}" : "{Control>}a{/Control}",
      );
      const selection = window.getSelection()?.toString() ?? "";
      expect(selection).toContain("Rendered file body.");
      expect(selection).not.toContain("Transcript text from the chat thread.");
    };

    await userEvent.click(screen.getByText("Rendered file body."));
    await expectFileOnlySelection();
    // A toggled checkbox keeps focus on an input inside the preview.
    await userEvent.click(screen.getByRole("checkbox"));
    await expectFileOnlySelection();
  });
});

describe("folder switching, binary downloads, and media retries", () => {
  it("switches to host folder browsing on path_not_file and keeps mixed-slash Windows trails", async () => {
    using _settings = setup();
    const onNavigateFolder = vi.fn();
    state.filePending = true;
    state.fileIsFile = false;
    state.fileIsNotFile = false;
    state.assetUrl = { _tag: "Failure" };
    const renderHost = (relativePath: string, folderTrail?: string) => (
      <FilePreviewPanel
        environmentId={environmentId}
        cwd={"C:\\workspace"}
        projectName="Project"
        relativePath={relativePath}
        threadRef={threadRef}
        composerDraftTarget={threadRef}
        keybindings={[]}
        availableEditors={[]}
        openInShortcutEnabled={false}
        revealLine={null}
        revealRequestId={0}
        onOpenFile={vi.fn()}
        onNavigateFolder={onNavigateFolder}
        folderTrail={folderTrail}
        onPendingChange={vi.fn()}
        selectedFilePending={false}
        workspaceMutationId={null}
      />
    );
    await using screen = await render(renderHost("C:/Temp/sub.png", "C:\\Temp\\sub.png\\child.ts"));
    // While path type is still pending, an extension-like folder must not flash a media error.
    expect(screen.container.querySelector('[role="alert"]')).toBeNull();

    state.filePending = false;
    state.fileIsNotFile = true;
    state.readError = new ProjectReadFileError({
      cwd: "C:\\workspace",
      relativePath: "C:/Temp/sub.png",
      failure: "path_not_file",
    });
    await screen.rerender(renderHost("C:/Temp/sub.png", "C:\\Temp\\sub.png\\child.ts"));
    await vi.waitFor(() => {
      const tree = screen.container.querySelector('[role="tree"]');
      expect(tree?.getAttribute("data-browser-cwd")).toBe("C:\\Temp\\sub.png");
      expect(tree?.getAttribute("data-host-folder")).toBe("true");
    });
    expect(state.lastBrowserProps?.selectedPath).toBe("child.ts");

    state.lastBreadcrumbsProps?.onNavigateFolder("C:\\Temp");
    expect(onNavigateFolder).toHaveBeenCalledWith("C:\\Temp", "C:\\Temp\\sub.png\\child.ts", false);
  });

  it("shows localized binary card and download button for .bundle binary_file reads", async () => {
    using _settings = setup();
    state.fileIsFile = true;
    state.readError = new ProjectReadFileError({
      cwd: "/workspace",
      relativePath: "dist/app.bundle",
      failure: "binary_file",
    });
    const fetchMock = vi.fn(async () => new Response(new Uint8Array([0, 1, 2, 3])));
    using _fetch = stubGlobal("fetch", fetchMock);
    const clickSpy = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    using _click = { [Symbol.dispose]: () => clickSpy.mockRestore() };

    await using screen = await render(filePreview("dist/app.bundle"));
    await expect.element(screen.getByText("No preview for this file")).toBeVisible();
    await expect
      .element(screen.getByText("The file is binary and cannot be displayed as text."))
      .toBeVisible();
    expect(screen.container.textContent).toContain("bundle");

    await userEvent.click(screen.getByRole("button", { name: "Save file" }).first());
    await vi.waitFor(() => expect(fetchMock).toHaveBeenCalledOnce());
    expect(state.mintUrl).toHaveBeenCalledOnce();
    expect(clickSpy).toHaveBeenCalledOnce();
  });

  it.each(["diagram.png", "spec.pdf"] as const)(
    "offers a retry button when %s asset URL fails to load",
    async (fileName) => {
      using _settings = setup();
      state.assetUrl = { _tag: "Failure" };
      await using screen = await render(filePreview(fileName));
      const retry = screen.getByRole("button", { name: "Try again" });
      await expect.element(retry).toBeVisible();
      await userEvent.click(retry);
      expect(state.mintUrl).toHaveBeenCalledOnce();
    },
  );
});
