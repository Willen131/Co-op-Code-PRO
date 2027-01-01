import { MOBILE_FILES_PATH, type MobileFileRequest } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import "~/index.css";
import { act, render, stubGlobal } from "../../../test/render";
import { MobileFileLink } from "./MobileFileLink";

function stubFiles(
  reply: (
    request: typeof MobileFileRequest.Type,
    init: RequestInit,
  ) => Response | Promise<Response>,
) {
  return stubGlobal("fetch", async (url: string, init: RequestInit) => {
    expect(url).toBe(MOBILE_FILES_PATH);
    expect(init.credentials).toBe("same-origin");
    expect(init.signal).toBeInstanceOf(AbortSignal);
    return reply(JSON.parse(String(init.body)), init);
  });
}

function located(path: string) {
  return Response.json({ root: "/repo", path: path.slice("/repo/".length), directory: false });
}

function link(name: string) {
  return (
    <div className="flex h-[480px] w-[360px] flex-col">
      <MobileFileLink absolutePath={`/repo/${name}`} />
    </div>
  );
}

it.each([401, 403])("handles an empty HTTP %i as expired phone access", async (status) => {
  using _http = stubFiles(() => new Response(null, { status }));
  await using screen = await render(link("notes.txt"));
  await expect.element(screen.getByRole("alert").getByText(/Pair this phone again/)).toBeVisible();
});

it("offers a retry for network failures without asking the user to pair again", async () => {
  using _http = stubFiles(() => {
    throw new TypeError("Failed to fetch");
  });
  await using screen = await render(link("notes.txt"));
  await expect
    .element(screen.getByRole("alert").getByText(/Check the desktop connection/))
    .toBeVisible();
});

it("relocates a folder when the environment base changes and lists it on the same host", async () => {
  const requests: string[] = [];
  using _http = stubGlobal("fetch", async (url: string, init: RequestInit) => {
    const request: typeof MobileFileRequest.Type = JSON.parse(String(init.body));
    requests.push(`${request.action} ${url}`);
    if (request.action === "locate") {
      return Response.json({ root: "/repo", path: "docs", directory: true });
    }
    const name = new URL(url).hostname;
    return Response.json({ entries: [{ name, directory: false }] });
  });
  const folder = (host: string) => (
    <MobileFileLink absolutePath="/repo/docs" httpBaseUrl={`https://${host}/base/?old=true`} />
  );
  await using screen = await render(folder("first.test"));
  await expect.element(screen.getByText("first.test")).toBeVisible();
  await screen.rerender(folder("next.test"));
  await expect.element(screen.getByText("next.test")).toBeVisible();
  expect(requests).toEqual([
    `locate https://first.test${MOBILE_FILES_PATH}`,
    `list https://first.test${MOBILE_FILES_PATH}`,
    `locate https://next.test${MOBILE_FILES_PATH}`,
    `list https://next.test${MOBILE_FILES_PATH}`,
  ]);
});

it("recovers from locate and read errors with the filename and relevant guidance", async () => {
  let attempts = 0;
  let reads = 0;
  using _http = stubFiles((request) => {
    if (request.action === "locate") {
      if (++attempts === 1) return Response.json({ code: "outside_shared_roots" }, { status: 403 });
      return located(request.path);
    }
    if (++reads === 1) return Response.json({ code: "file_changed" }, { status: 409 });
    return new Response("Updated contents");
  });
  await using screen = await render(link("notes.txt"));
  const alert = screen.getByRole("alert");
  await expect.element(alert.getByText("notes.txt", { exact: true })).toBeVisible();
  await expect.element(alert.getByText(/add its folder/)).toBeVisible();
  const retry = screen.getByRole("button", { name: "Retry" });
  await retry.click();
  await expect.element(alert.getByText(/changed while loading/)).toBeVisible();
  await expect.element(alert.getByText("notes.txt", { exact: true })).toBeVisible();
  await retry.click();
  await expect.element(screen.getByText("Updated contents")).toBeVisible();
  expect([attempts, reads]).toEqual([2, 2]);
});

it("aborts superseded locate and read requests and ignores late responses", async () => {
  const pendingLocate = Promise.withResolvers<Response>();
  const pendingRead = Promise.withResolvers<Response>();
  const signals: AbortSignal[] = [];
  using _http = stubFiles((request, init) => {
    if (request.path === "/repo/a.txt" || request.path === "b.txt") {
      signals.push(init.signal!);
      return request.action === "locate" ? pendingLocate.promise : pendingRead.promise;
    }
    if (request.action === "locate") return located(request.path);
    return new Response("Current file");
  });
  using create = vi.spyOn(URL, "createObjectURL");
  await using screen = await render(link("a.txt"));
  await vi.waitFor(() => expect(signals).toHaveLength(1));
  await screen.rerender(link("b.txt"));
  await vi.waitFor(() => expect(signals).toHaveLength(2));
  expect(signals[0]?.aborted).toBe(true);
  await screen.rerender(link("c.txt"));
  await expect.element(screen.getByText("Current file")).toBeVisible();
  expect(signals[1]?.aborted).toBe(true);
  await act(async () => {
    pendingLocate.resolve(located("/repo/a.txt"));
    pendingRead.resolve(new Response("Stale contents"));
    await Promise.all([pendingLocate.promise, pendingRead.promise]);
  });
  await expect.element(screen.getByText("Current file")).toBeVisible();
  expect(create).toHaveBeenCalledTimes(1);
});

it("renders read-only Markdown without fetching embedded images, and supports audio and video blobs", async () => {
  using _http = stubFiles((request) => {
    if (request.action === "locate") return located(request.path);
    if (request.path === "readme.md")
      return new Response("# Release notes\n\n![example](/example.png)");
    return new Response(new Uint8Array([0, 1]), {
      headers: { "content-type": "application/octet-stream" },
    });
  });
  await using screen = await render(link("readme.md"));
  await expect.element(screen.getByRole("heading", { name: "Release notes" })).toBeVisible();
  expect(screen.container.querySelector("img")).toBeNull();
  await screen.rerender(link("speech.wav"));
  await expect.element(screen.getByLabelText("speech.wav")).toBeVisible();
  expect(screen.container.querySelector<HTMLAudioElement>("audio[controls]")?.src).toMatch(
    /^blob:/,
  );
  await screen.rerender(link("clip.mp4"));
  await expect.element(screen.getByLabelText("clip.mp4")).toBeVisible();
  expect(screen.container.querySelector<HTMLVideoElement>("video[controls]")?.src).toMatch(
    /^blob:/,
  );
});

it("distinguishes oversized text from binary content and provides downloads for both", async () => {
  using _http = stubFiles((request) => {
    if (request.action === "locate") return located(request.path);
    if (request.path === "binary.txt") return new Response(new Uint8Array(1024 * 1024 + 1));
    return new Response(request.path === "log.txt" ? "x".repeat(1024 * 1024 + 1) : "A\0B");
  });
  await using screen = await render(link("log.txt"));
  const download = screen.getByRole("link", { name: "Download" });
  await expect.element(screen.getByText(/text preview limit is 1 MB/)).toBeVisible();
  await expect.element(download).toHaveAttribute("download", "log.txt");
  await screen.rerender(link("data.bin"));
  await expect.element(screen.getByText(/Binary file preview unavailable/)).toBeVisible();
  await expect.element(download).toHaveAttribute("download", "data.bin");
  await screen.rerender(link("binary.txt"));
  await expect.element(download).toHaveAttribute("download", "binary.txt");
  await expect.element(screen.getByText(/Binary file preview unavailable/)).toBeVisible();
});

it("normalizes mixed Windows slashes and drive-letter casing before locate", async () => {
  const locatedPaths: string[] = [];
  using _http = stubFiles((request) => {
    if (request.action === "locate") {
      locatedPaths.push(request.path);
      return Response.json({
        root: "C:\\Repo",
        path: "docs\\guide.txt",
        directory: false,
      });
    }
    expect(request.action).toBe("read");
    expect(request.root).toBe("C:\\Repo");
    expect(request.path).toBe("docs/guide.txt");
    return new Response("Windows normalized content");
  });

  await using screen = await render(
    <div className="flex h-[480px] w-[360px] flex-col">
      <MobileFileLink absolutePath="c:/Repo/docs\\guide.txt" />
    </div>,
  );
  await expect.element(screen.getByText("Windows normalized content")).toBeVisible();
  expect(locatedPaths).toEqual(["C:\\Repo\\docs\\guide.txt"]);
});
