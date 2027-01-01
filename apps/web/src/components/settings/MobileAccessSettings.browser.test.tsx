import {
  AuthSessionId,
  type MobileAccessCommand,
  type MobileAccessState,
} from "@coop-code/contracts";
import { QrCode } from "@coop-code/shared/qrCode";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";
import "~/index.css";
import { act, fakeTimers, render, stubGlobal } from "../../../test/render";
import { MobileFileLink } from "../files/MobileFileLink";
import { MobileSharedFiles } from "./MobileSharedFiles";
import { MobileAccessSettingsPage } from "./MobileAccessSettings";

it("fits the phone viewport and lets the desktop owner pair and revoke a device", async () => {
  await page.viewport(390, 844);
  const disabled: MobileAccessState = {
    enabled: false,
    status: "unchecked",
    autoClose: true,
    mapped: false,
    devices: [],
    origin: null,
  };
  const enabled: MobileAccessState = {
    ...disabled,
    enabled: true,
    fileMode: "folders",
    folders: ["/shared/notes"],
    status: "available",
    mapped: true,
    origin: "https://a-long-workstation-name.example.ts.net",
    devices: [
      {
        sessionId: AuthSessionId.make("phone"),
        name: "Safari · iOS with a long browser name for the viewport",
        issuedAt: 0,
        lastActiveAt: 0,
        connected: true,
      },
    ],
  };
  const commands: MobileAccessCommand["action"][] = [];
  using _bridge = stubGlobal("desktopBridge", {
    manageMobileAccess: async (input: MobileAccessCommand): Promise<MobileAccessState> => {
      commands.push(input.action);
      switch (input.action) {
        case "enable":
          return enabled;
        case "pair":
          return {
            ...enabled,
            pairing: {
              url: enabled.origin + "/pair#token=fixture-only",
              expiresAt: 4_102_444_800_000,
            },
          };
        case "revoke":
          return { ...enabled, devices: [] };
        default:
          return disabled;
      }
    },
  });
  await using _screen = await render(<MobileAccessSettingsPage />, {
    router: "/settings/mobile-access",
  });
  const toggle = page.getByRole("switch", { name: "Enable Tailscale mobile access" });
  await expect.element(toggle).not.toBeDisabled();
  await expect
    .element(page.getByText(/All registered projects and their verified worktrees/))
    .toBeVisible();
  expect(commands).toEqual(["status"]);
  await toggle.click();
  await expect
    .element(page.getByText(/their verified worktrees and the folders you add below/))
    .toBeVisible();
  await expect.element(page.getByText("/shared/notes")).toBeVisible();
  using _timers = fakeTimers();
  using encode = vi.spyOn(QrCode, "encodeText");
  await page.getByRole("button", { name: "Generate pairing QR code" }).click();
  await expect.element(page.getByRole("img", { name: "Phone pairing QR code" })).toBeVisible();
  await act(() => vi.advanceTimersByTime(2_000));
  expect(encode).toHaveBeenCalledTimes(1);
  expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
    document.documentElement.clientWidth,
  );
  await page.getByRole("button", { name: "Revoke", exact: true }).click();
  await expect.element(page.getByText("No paired phones.")).toBeVisible();
  expect(commands).toEqual(["status", "enable", "pair", "revoke"]);
});

it("resolves a linked file through the phone share and reads it without a filesystem grant", async () => {
  using _http = stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    const request = JSON.parse(String(init.body));
    if (request.action === "locate" && request.path === "/repo/src/readme.md")
      return Response.json({ root: "/repo", path: "src/readme.md", directory: false });
    if (request.action === "read" && request.root === "/repo" && request.path === "src/readme.md")
      return new Response("Shared link content");
    return new Response(null, { status: 404 });
  });
  await using screen = await render(<MobileFileLink absolutePath="/repo/src/readme.md" />);
  await expect.element(screen.getByText("Shared link content")).toBeVisible();
});

it("renders native bridge links alongside inline MobileSharedFiles preview on CoopMobileFiles/1 without horizontal overflow", async () => {
  await page.viewport(390, 844);
  using _ua = vi
    .spyOn(navigator, "userAgent", "get")
    .mockReturnValue("Mozilla/5.0 CoopMobileFiles/1");
  const filePath = "/Users/example-developer/workspaces/very-long-repository-name/src/readme.md";
  const dirPath = "/Users/example-developer/workspaces/very-long-repository-name/src";
  const actions: string[] = [];
  using _http = stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    const request = JSON.parse(String(init.body));
    actions.push(String(request.action));
    if (request.action === "locate" && request.path === filePath)
      return Response.json({
        root: "/Users/example-developer/workspaces/very-long-repository-name",
        path: "src/readme.md",
        directory: false,
      });
    if (request.action === "locate" && request.path === dirPath)
      return Response.json({
        root: "/Users/example-developer/workspaces/very-long-repository-name",
        path: "src",
        directory: true,
      });
    if (request.action === "stat" && request.path === "src/readme.md")
      return Response.json({
        size: "Inline drawer preview content".length,
        revision: "rev-readme-1",
      });
    if (request.action === "read" && request.path === "src/readme.md")
      return new Response("Inline drawer preview content");
    if (request.action === "list" && request.path === "src")
      return Response.json({ entries: [{ name: "readme.md", directory: false }] });
    return new Response(null, { status: 404 });
  });

  {
    await using screen = await render(<MobileFileLink absolutePath={filePath} />);
    await expect.element(screen.getByText("Inline drawer preview content")).toBeVisible();
    expect(actions).toEqual(["locate", "stat", "read"]);
    await expect.element(screen.getByText("Read-only file sharing")).not.toBeInTheDocument();
    await expect.element(screen.getByText("Read-only")).toBeVisible();

    const titleButton = screen.getByRole("button", { name: "readme.md" });
    await expect.element(titleButton).toHaveAttribute("aria-expanded", "false");
    await expect.element(screen.getByText(filePath)).not.toBeInTheDocument();
    await titleButton.click();
    await expect.element(titleButton).toHaveAttribute("aria-expanded", "true");
    await expect.element(screen.getByText(filePath)).toBeVisible();
    await titleButton.click();
    await expect.element(titleButton).toHaveAttribute("aria-expanded", "false");
    await expect.element(screen.getByText(filePath)).not.toBeInTheDocument();

    const expectedQueryBase = new URLSearchParams({
      root: "/Users/example-developer/workspaces/very-long-repository-name",
      path: "src/readme.md",
      kind: "file",
    });
    const actionBarEl = screen.container.querySelector("[data-mobile-action-bar]");
    expect(actionBarEl).not.toBeNull();
    const actionBar = page.elementLocator(actionBarEl!);
    await expect
      .element(actionBar.getByRole("link", { name: "Native preview" }))
      .toHaveAttribute("href", `/mobile/shared-file?${expectedQueryBase}&mode=preview`);
    await expect
      .element(actionBar.getByRole("link", { name: "Download" }))
      .toHaveAttribute("download", "readme.md");
    await expect
      .element(actionBar.getByRole("link", { name: "Reveal in Files" }))
      .toHaveAttribute("href", `/mobile/shared-file?${expectedQueryBase}&mode=reveal`);

    await screen.getByRole("button", { name: "More actions" }).click();
    const menu = page.getByRole("menu");
    await expect.element(menu).toBeVisible();
    await expect.element(menu.getByText(filePath)).toBeVisible();
    await expect.element(menu.getByRole("menuitem", { name: "Copy path" })).toBeVisible();
    await expect
      .element(menu.getByRole("menuitem", { name: "Native preview" }))
      .toHaveAttribute("href", `/mobile/shared-file?${expectedQueryBase}&mode=preview`);
    await expect
      .element(menu.getByRole("menuitem", { name: "Reveal in Files" }))
      .toHaveAttribute("href", `/mobile/shared-file?${expectedQueryBase}&mode=reveal`);
    await expect.element(menu.getByRole("menuitem", { name: "Refresh" })).toBeVisible();
    expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
      document.documentElement.clientWidth,
    );
  }

  await using screen = await render(<MobileFileLink absolutePath={dirPath} />);
  await expect.element(screen.getByRole("button", { name: "readme.md" })).toBeVisible();
  const expectedDirQuery = new URLSearchParams({
    root: "/Users/example-developer/workspaces/very-long-repository-name",
    path: "src",
    kind: "directory",
    mode: "reveal",
  });
  const dirActionBarEl = screen.container.querySelector("[data-mobile-action-bar]");
  expect(dirActionBarEl).not.toBeNull();
  await expect
    .element(page.elementLocator(dirActionBarEl!).getByRole("link", { name: "Open folder" }))
    .toHaveAttribute("href", `/mobile/shared-file?${expectedDirQuery}`);
  expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
    document.documentElement.clientWidth,
  );
});

it("browses a shared directory, previews text and returns to its listing", async () => {
  const send = vi.fn(async (_url: string, init: RequestInit) => {
    const request = JSON.parse(String(init.body));
    if (request.action === "read") return new Response("File preview content");
    return Response.json({
      entries:
        request.action === "roots"
          ? [{ name: "project", directory: true }]
          : [{ name: "readme.txt", directory: false }],
    });
  });
  using _http = stubGlobal("fetch", send);
  await using screen = await render(<MobileSharedFiles />);
  await screen.getByRole("button", { name: "project/" }).click();
  await screen.getByRole("button", { name: "readme.txt" }).click();
  await expect.element(screen.getByText("File preview content")).toBeVisible();
  await expect
    .element(screen.getByRole("link", { name: "Download" }))
    .toHaveAttribute("download", "readme.txt");
  await screen.getByRole("button", { name: "Back" }).click();
  await expect.element(screen.getByRole("button", { name: "readme.txt" })).toBeVisible();
});

it("formats Windows paths, previews and zooms an image, and revokes blob URLs on navigation", async () => {
  await page.viewport(390, 844);
  const filePath = "F:\\media\\capture-preview.png";
  const pngBytes = Uint8Array.from(
    atob(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=",
    ),
    (char) => char.charCodeAt(0),
  );
  using _http = stubGlobal("fetch", async (_url: string, init: RequestInit) => {
    const request = JSON.parse(String(init.body));
    if (request.action === "locate" && request.path === filePath)
      return Response.json({
        root: "F:\\",
        path: "media/capture-preview.png",
        directory: false,
      });
    if (
      request.action === "read" &&
      request.root === "F:\\" &&
      request.path === "media/capture-preview.png"
    )
      return new Response(new Blob([pngBytes], { type: "image/png" }), {
        headers: { "content-type": "image/png" },
      });
    if (request.action === "list" && request.root === "F:\\" && request.path === "media")
      return Response.json({
        entries: [{ name: "capture-preview.png", directory: false }],
      });
    if (request.action === "list" && request.root === "F:\\" && request.path === "")
      return Response.json({ entries: [{ name: "media", directory: true }] });
    if (request.action === "roots")
      return Response.json({
        entries: [
          { name: "C:\\", directory: true },
          { name: "D:\\", directory: true },
          { name: "F:\\", directory: true },
        ],
      });
    return new Response(null, { status: 404 });
  });
  using revokeSpy = vi.spyOn(URL, "revokeObjectURL");

  await using screen = await render(
    <div className="flex h-[640px] w-[390px] flex-col">
      <MobileFileLink absolutePath={filePath} />
    </div>,
  );

  await expect.element(screen.getByRole("img", { name: "capture-preview.png" })).toBeVisible();
  const canvas = screen.container.querySelector("[data-mobile-image-canvas]");
  expect(canvas).not.toBeNull();
  expect(getComputedStyle(canvas!).touchAction).toBe("none");
  await expect.element(screen.getByText(`PNG · ${pngBytes.byteLength}B · 1×1`)).toBeVisible();

  await page.elementLocator(canvas!).dblClick();
  const resetZoom = screen.getByRole("button", { name: "Reset zoom" });
  await expect.element(resetZoom).toBeVisible();
  await expect.element(resetZoom).toHaveTextContent("250%");
  await resetZoom.click();
  await expect.element(resetZoom).not.toBeInTheDocument();

  const fileTitleButton = screen.getByRole("button", { name: /capture-pre view\.png/ });
  await expect.element(fileTitleButton).toHaveAttribute("aria-expanded", "false");
  await fileTitleButton.click();
  await expect.element(fileTitleButton).toHaveAttribute("aria-expanded", "true");
  await expect.element(screen.getByText(filePath)).toBeVisible();
  expect(screen.container.textContent).not.toContain("F:\\ / media");
  expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
    document.documentElement.clientWidth,
  );

  await screen.getByRole("button", { name: "Back" }).click();
  await expect.element(screen.getByRole("button", { name: "capture-preview.png" })).toBeVisible();
  expect(revokeSpy).toHaveBeenCalledTimes(1);
  expect(revokeSpy).toHaveBeenCalledWith(expect.stringMatching(/^blob:/));

  await screen.getByRole("button", { name: "media" }).click();
  await expect.element(screen.getByText("F:\\media")).toBeVisible();

  await screen.getByRole("button", { name: "Back" }).click();
  await expect.element(screen.getByRole("button", { name: "media/" })).toBeVisible();

  await screen.getByRole("button", { name: "Back" }).click();
  await expect.element(screen.getByRole("button", { name: "C:\\", exact: true })).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "D:\\", exact: true })).toBeVisible();
  await expect.element(screen.getByRole("button", { name: "F:\\", exact: true })).toBeVisible();
  expect(screen.container.textContent).not.toContain("C:\\/");
  expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
    document.documentElement.clientWidth,
  );
});
