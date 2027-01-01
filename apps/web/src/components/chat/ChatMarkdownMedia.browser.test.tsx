import type { PreparedConnection } from "@coop-code/client-runtime/connection";
import { EnvironmentId, ThreadId } from "@coop-code/contracts";
import remarkParse from "remark-parse";
import { unified } from "unified";
import { describe, expect, it, vi } from "vite-plus/test";

import { render } from "../../../test/render";
import { useAssetUrlRefresh } from "../../assets/assetUrls";
import { useRightPanelStore } from "../../rightPanelStore";
import { ChatMarkdownAssetImage, markdownImageCopy } from "./ChatMarkdownMedia";

// Every evaluation of the URL query is one mint: the first read, then one per refresh.
const assetQuery = vi.hoisted(() => ({
  mints: 0,
  failPaths: new Set<string>(),
  fileAccess: {
    canReadFiles: true,
    isPending: false,
    error: null as string | null,
    mobileAccess: undefined as boolean | undefined,
  },
}));
vi.mock(import("~/state/assets"), async (original) => {
  const { Cause } = await import("effect");
  const { AsyncResult, Atom } = await import("effect/reactivity");
  const createUrl = Atom.family((key: string) =>
    Atom.make(() => {
      assetQuery.mints += 1;
      const input = JSON.parse(key) as { readonly resource?: { readonly path?: string } };
      if (input.resource?.path && assetQuery.failPaths.has(input.resource.path)) {
        return AsyncResult.failure<{ readonly relativeUrl: string; readonly expiresAt: number }>(
          Cause.die("unavailable"),
        );
      }
      return AsyncResult.success({
        relativeUrl:
          "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7",
        expiresAt: Number.MAX_SAFE_INTEGER,
      });
    }).pipe(Atom.keepAlive),
  );
  const actual = await original();
  return {
    ...actual,
    assetEnvironment: {
      ...actual.assetEnvironment,
      createUrl: (target: { readonly input: unknown }) => createUrl(JSON.stringify(target.input)),
    },
  };
});
vi.mock(import("~/state/session"), async (original) => {
  const { Option } = await import("effect");
  const { PrimaryConnectionTarget } = await import("@coop-code/client-runtime/connection");
  const { EnvironmentId } = await import("@coop-code/contracts");
  const target = new PrimaryConnectionTarget({
    environmentId: EnvironmentId.make("environment-1"),
    label: "Local",
    httpBaseUrl: "http://localhost:1",
    wsBaseUrl: "ws://localhost:1",
  });
  const prepared: PreparedConnection = {
    environmentId: target.environmentId,
    label: target.label,
    httpBaseUrl: target.httpBaseUrl,
    socketUrl: target.wsBaseUrl,
    httpAuthorization: null,
    target,
  };
  return {
    ...(await original()),
    usePreparedConnection: () => Option.some(prepared),
  };
});
vi.mock(import("~/state/filesystem"), async (original) => ({
  ...(await original()),
  useFilesystemReadAccess: () => assetQuery.fileAccess,
}));

describe("ChatMarkdownAssetImage", () => {
  const setup = (
    fileAccess: {
      readonly canReadFiles: boolean;
      readonly isPending: boolean;
      readonly error: string | null;
      readonly mobileAccess?: boolean | undefined;
    } = { canReadFiles: true, isPending: false, error: null },
  ) => {
    assetQuery.mints = 0;
    assetQuery.failPaths.clear();
    assetQuery.fileAccess = {
      canReadFiles: fileAccess.canReadFiles,
      isPending: fileAccess.isPending,
      error: fileAccess.error,
      mobileAccess: fileAccess.mobileAccess,
    };
  };

  it("does not re-mint an unchanged workspace image's URL on remount", async () => {
    setup();
    const image = (
      <ChatMarkdownAssetImage
        environmentId={EnvironmentId.make("environment-1")}
        resource={{
          _tag: "workspace-file",
          threadId: ThreadId.make("thread-1"),
          path: "docs/diagram.png",
        }}
        alt="diagram"
        workspaceMutationId="mutation-1"
      />
    );

    {
      await using screen = await render(image);
      await expect.element(screen.getByRole("img", { name: "diagram" })).toBeInTheDocument();
    }
    // The first mount at a known revision re-mints the cached URL once.
    expect(assetQuery.mints).toBe(2);

    await using screen = await render(<ChatMarkdownAssetImage {...image.props} />);
    await expect.element(screen.getByRole("img", { name: "diagram" })).toBeInTheDocument();
    expect(assetQuery.mints).toBe(2);
  });

  it("does not mint a workspace URL on refresh after the phone loses access", async () => {
    setup({ canReadFiles: false, isPending: false, error: null });
    const refreshed = vi.fn();
    function RefreshButton() {
      const refresh = useAssetUrlRefresh(EnvironmentId.make("environment-1"), {
        _tag: "workspace-file",
        threadId: ThreadId.make("thread-1"),
        path: "shared/expired.png",
      });
      return (
        <button type="button" onClick={() => void refresh().then(refreshed)}>
          Refresh
        </button>
      );
    }
    await using screen = await render(<RefreshButton />);
    await screen.getByRole("button", { name: "Refresh" }).click();
    expect(refreshed).toHaveBeenCalledWith(null);
    expect(assetQuery.mints).toBe(0);
  });

  it("loads shared workspace images in a mobile session and shows shared-folder guidance on server rejection", async () => {
    setup({ canReadFiles: false, isPending: false, error: null, mobileAccess: true });
    assetQuery.failPaths.add("outside/secret.png");

    {
      await using screen = await render(
        <ChatMarkdownAssetImage
          environmentId={EnvironmentId.make("environment-1")}
          resource={{
            _tag: "workspace-file",
            threadId: ThreadId.make("thread-1"),
            path: "shared/photo.png",
          }}
          alt="shared photo"
        />,
      );
      await expect.element(screen.getByRole("img", { name: "shared photo" })).toBeInTheDocument();
    }

    {
      await using screen = await render(
        <ChatMarkdownAssetImage
          environmentId={EnvironmentId.make("environment-1")}
          resource={{
            _tag: "workspace-file",
            threadId: ThreadId.make("thread-1"),
            path: "outside/secret.png",
          }}
          alt="secret photo"
        />,
      );
      await expect
        .element(screen.getByText(/This file is not in a shared folder or is unavailable\./))
        .toBeVisible();
      await expect.element(screen.getByText(/Pair again with a new link/)).not.toBeInTheDocument();
    }

    setup({ canReadFiles: false, isPending: false, error: null });
    await using screen = await render(
      <ChatMarkdownAssetImage
        environmentId={EnvironmentId.make("environment-1")}
        resource={{
          _tag: "workspace-file",
          threadId: ThreadId.make("thread-1"),
          path: "blocked/photo.png",
        }}
        alt="blocked photo"
      />,
    );
    await expect
      .element(
        screen.getByText(
          /This connection cannot read host files\. Pair again with a new link to view it\./,
        ),
      )
      .toBeVisible();
  });

  it("falls back to opening the file panel from unavailable mobile image and video assets", async () => {
    setup({ canReadFiles: false, isPending: false, error: null, mobileAccess: true });
    assetQuery.failPaths.add("/shared/photo.heic");
    assetQuery.failPaths.add("/shared/clip.mkv");
    const openFile = vi.fn();
    const prevOpenFile = useRightPanelStore.getState().openFile;
    useRightPanelStore.setState({ openFile });
    using _restore = {
      [Symbol.dispose]: () => useRightPanelStore.setState({ openFile: prevOpenFile }),
    };

    const envId = EnvironmentId.make("environment-1");
    const threadId = ThreadId.make("thread-1");

    {
      await using screen = await render(
        <ChatMarkdownAssetImage
          environmentId={envId}
          resource={{ _tag: "media-file", threadId, path: "/shared/photo.heic" }}
          alt="photo.heic"
        />,
      );
      const openBtn = screen.getByRole("button", { name: "Open file" });
      await expect.element(openBtn).toBeVisible();
      await openBtn.click();
      expect(openFile).toHaveBeenCalledWith(
        { environmentId: envId, threadId },
        "/shared/photo.heic",
      );
    }

    openFile.mockClear();
    {
      await using screen = await render(
        <ChatMarkdownAssetImage
          environmentId={envId}
          resource={{ _tag: "media-file", threadId, path: "/shared/clip.mkv" }}
          kind="video"
          alt="clip.mkv"
        />,
      );
      const openBtn = screen.getByRole("button", { name: "Open file" });
      await expect.element(openBtn).toBeVisible();
      await openBtn.click();
      expect(openFile).toHaveBeenCalledWith({ environmentId: envId, threadId }, "/shared/clip.mkv");
    }
  });
});

describe("markdownImageCopy", () => {
  it("copies an image whose path has a space as Markdown that is still that image", () => {
    // Raw HTML <img> and <picture> sources reach the copy with the space unencoded.
    const copied = markdownImageCopy("Shot", "/work/my shot.png", undefined);
    const [block] = unified().use(remarkParse).parse(copied).children;
    const images =
      block?.type === "paragraph" ? block.children.filter((node) => node.type === "image") : [];
    expect(images.map((image) => decodeURI(image.url))).toEqual(["/work/my shot.png"]);
  });
});
