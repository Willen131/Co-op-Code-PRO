import { createMemoryHistory } from "@tanstack/react-router";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
import "~/components/ChatView";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import stylesheet from "~/index.css?inline";
import { getRouter } from "~/router";
import { appAtomRegistry } from "~/rpc/atomRegistry";
import {
  ENVIRONMENT_ID,
  assistantItem,
  installFakeEnvironment,
  threadWithHistory,
  type FakeDriver,
} from "../../test/fakeEnvironment";
import { act, render } from "../../test/render";

vi.mock("~/components/sidebar/threadSidebarFusion.storage", { spy: true });

vi.mock("../../../../packages/client-runtime/src/connection/driver.ts", async (importOriginal) => {
  const [actual, { fakeDriver }, Layer] = await Promise.all([
    importOriginal<{ readonly ConnectionDriver: Context.Key<unknown, FakeDriver> }>(),
    import("../../test/fakeEnvironment"),
    import("effect/Layer"),
  ]);
  return { ...actual, layer: Layer.succeed(actual.ConnectionDriver, fakeDriver) };
});

vi.mock(import("~/rpc/requestLatencyState"), async (original) => ({
  ...(await original()),
  trackRpcRequestSent: () => {},
}));

describe("ThreadRouteView unkeyed switching & zero-flicker rendering", () => {
  it("reuses ChatView in-place with zero gray skeleton, isolates composer popovers, and renders Markdown synchronously", async () => {
    appAtomRegistry.reset();
    using _registry = { [Symbol.dispose]: () => appAtomRegistry.reset() };
    const style = document.head.appendChild(document.createElement("style"));
    style.textContent = stylesheet;
    using _style = { [Symbol.dispose]: () => style.remove() };

    const threadA = threadWithHistory("unkeyed-switch-a", 1);
    const baseB = threadWithHistory("unkeyed-switch-b", 2);
    const threadB = {
      ...baseB,
      items: baseB.items.map((item, index) =>
        index === 1
          ? assistantItem(
              baseB.id,
              baseB.runs[0]!.id,
              item.id,
              item.ordinal,
              "# Synchronous Heading\n\n```ts\nexport const ready = true;\n```",
            )
          : item,
      ),
    };
    using _environment = installFakeEnvironment([threadA, threadB]);
    __setClientSettingsForTests({
      ...DEFAULT_CLIENT_SETTINGS,
      onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
    });
    await page.viewport(1400, 900);

    const router = getRouter(
      createMemoryHistory({ initialEntries: [`/${ENVIRONMENT_ID}/${threadA.id}`] }),
    );
    await router.load();
    await using app = await render(<AppRoot router={router} />, { router: false });
    await expect.element(page.getByText(`Answer 0 for ${threadA.id}.`)).toBeVisible();

    const composerFormBefore = app.container.querySelector<HTMLFormElement>(
      '[data-chat-composer-form="true"]',
    );
    const composerBefore = app.container.querySelector<HTMLElement>(
      '[data-testid="composer-editor"]',
    );
    expect(composerFormBefore).not.toBeNull();
    expect(composerBefore).not.toBeNull();
    await act(() => {
      composerBefore!.focus();
    });
    expect(document.activeElement).toBe(composerBefore);

    // Track whether any gray aria-busy skeleton or raw "# Synchronous Heading" ever flashes.
    let sawGraySkeleton = false;
    let sawRawMarkdownHeading = false;
    const observer = new MutationObserver(() => {
      if (
        app.container.querySelector('[aria-busy="true"].bg-muted, [aria-busy="true"] .bg-muted')
      ) {
        sawGraySkeleton = true;
      }
      if (app.container.textContent?.includes("# Synchronous Heading")) {
        sawRawMarkdownHeading = true;
      }
    });
    observer.observe(app.container, { childList: true, subtree: true, characterData: true });
    using _observer = { [Symbol.dispose]: () => observer.disconnect() };

    await act(() =>
      router.navigate({
        to: "/$environmentId/$threadId",
        params: { environmentId: ENVIRONMENT_ID, threadId: threadB.id },
      }),
    );

    await expect
      .element(page.getByRole("heading", { name: "Synchronous Heading", exact: true }))
      .toBeVisible();
    expect(app.container.querySelector(".chat-markdown-codeblock")).not.toBeNull();
    // Unkeyed ChatView and ChatComposer stay mounted in-place across server thread switches.
    expect(app.container.querySelector('[data-chat-composer-form="true"]')).toBe(
      composerFormBefore,
    );
    expect(sawGraySkeleton).toBe(false);
    expect(sawRawMarkdownHeading).toBe(false);
    await vi.waitFor(() => {
      const activeEditor = app.container.querySelector<HTMLElement>(
        '[data-testid="composer-editor"]',
      );
      expect(activeEditor).not.toBeNull();
      expect(document.activeElement).toBe(activeEditor);
    });

    // Minimap immediately initializes in-view and single current anchor without manual scrolling.
    await vi.waitFor(() => {
      const strips = [...app.container.querySelectorAll<HTMLSpanElement>("[data-minimap-strip]")];
      expect(strips).toHaveLength(2);
      expect(strips.some((strip) => strip.dataset.inView === "true")).toBe(true);
      expect(strips.filter((strip) => strip.dataset.current === "true")).toHaveLength(1);
    });

    // Returning to an already-visited thread reuses LegendList's scroll container in-place too.
    const timelineScrollOnB = app.container.querySelector<HTMLElement>(".messages-timeline-scroll");
    expect(timelineScrollOnB).not.toBeNull();
    await act(() =>
      router.navigate({
        to: "/$environmentId/$threadId",
        params: { environmentId: ENVIRONMENT_ID, threadId: threadA.id },
      }),
    );
    await expect.element(page.getByText(`Answer 0 for ${threadA.id}.`)).toBeVisible();
    expect(app.container.querySelector('[data-chat-composer-form="true"]')).toBe(
      composerFormBefore,
    );
    expect(app.container.querySelector(".messages-timeline-scroll")).toBe(timelineScrollOnB);
    expect(sawGraySkeleton).toBe(false);
  });
});
