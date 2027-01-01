import { createMemoryHistory } from "@tanstack/react-router";
import { scopeProjectRef } from "@coop-code/client-runtime/environment";
import { ProjectId } from "@coop-code/contracts";
import { DEFAULT_CLIENT_SETTINGS } from "@coop-code/contracts/settings";
import type * as Context from "effect/Context";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { AppRoot } from "~/AppRoot";
// The draft route loads ChatView lazily; importing it here keeps its first transform out of the test's timeout.
import "~/components/ChatView";
import { DraftId, useComposerDraftStore } from "~/composerDraftStore";
import { __setClientSettingsForTests } from "~/hooks/useSettings";
import { getRouter } from "~/router";
import { useUiStateStore } from "~/uiStateStore";
import {
  ENVIRONMENT_ID,
  PROJECT_ID,
  installFakeEnvironment,
  type FakeDriver,
} from "../../../test/fakeEnvironment";
import { render } from "../../../test/render";

// The socket is the only fake layer; see test/appScenarios.renders.tsx.
vi.mock(
  "../../../../../packages/client-runtime/src/connection/driver.ts",
  async (importOriginal) => {
    const [actual, { fakeDriver }, Layer] = await Promise.all([
      importOriginal<{ readonly ConnectionDriver: Context.Key<unknown, FakeDriver> }>(),
      import("../../../test/fakeEnvironment"),
      import("effect/Layer"),
    ]);
    return { ...actual, layer: Layer.succeed(actual.ConnectionDriver, fakeDriver) };
  },
);

vi.mock(import("~/rpc/requestLatencyState"), async (original) => ({
  ...(await original()),
  trackRpcRequestSent: () => {},
}));

const betaProject = { id: ProjectId.make("project-beta"), title: "beta" };

it("the new-thread project picker follows the manual sidebar project order", async () => {
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(1280, 800);
  await using _viewport = {
    [Symbol.asyncDispose]: () => page.viewport(viewport.width, viewport.height),
  };
  using _environment = installFakeEnvironment([], {
    extraProjects: [{ id: ProjectId.make("project-alpha"), title: "alpha" }, betaProject],
  });
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
    sidebarProjectSortOrder: "manual",
  });
  useUiStateStore.setState({
    projectOrder: [
      `${ENVIRONMENT_ID}:/workspace/beta`,
      `${ENVIRONMENT_ID}:/workspace/render`,
      `${ENVIRONMENT_ID}:/workspace/alpha`,
    ],
  });
  using _order = { [Symbol.dispose]: () => useUiStateStore.setState({ projectOrder: [] }) };
  const draftId = DraftId.make("draft-manual-order");
  useComposerDraftStore
    .getState()
    .setProjectDraftThreadId(scopeProjectRef(ENVIRONMENT_ID, PROJECT_ID), draftId);

  const router = getRouter(createMemoryHistory({ initialEntries: [`/draft/${draftId}`] }));
  await router.load();
  // Focus the test iframe before mount so the picker click doesn't also trigger ChatView's window-focus handler.
  window.focus();
  await using _app = await render(<AppRoot router={router} />, {
    // AppRoot brings its own router.
    router: false,
  });
  // The shell snapshot has arrived once the sidebar lists the project.
  await expect.element(page.getByText("render", { exact: true }).first()).toBeVisible();
  const trigger = document.querySelector<HTMLElement>("[data-draft-project-trigger]");
  if (!trigger) throw new Error("The draft project picker did not render.");
  await userEvent.click(page.elementLocator(trigger));
  await expect.element(page.getByRole("option", { name: "beta" })).toBeVisible();

  // The draft's own project leads; the rest keep the sidebar's order.
  await vi.waitFor(() => {
    expect(
      page
        .getByRole("option")
        .elements()
        .map((option) => option.textContent),
    ).toEqual([
      expect.stringMatching(/render$/),
      expect.stringMatching(/beta$/),
      expect.stringMatching(/alpha$/),
      "Add project",
    ]);
  });

  await userEvent.keyboard("{Escape}");
  const toggle = page.getByRole("button", { name: "Toggle Sidebar" }).first();
  if (toggle.elements()[0]?.getAttribute("aria-pressed") === "false") await toggle.click();
  await page.getByRole("button", { name: "New thread", exact: true }).click();
  const labels = page
    .getByRole("region", { name: "New thread" })
    .getByText("No folder", { exact: true });
  await expect.element(labels.first()).toBeVisible();
  await expect.element(labels.last()).toBeVisible();
  expect(labels.elements()).toHaveLength(2);
  expect(labels.elements()[0]?.closest(".composer-hero-pill-bar")).not.toBeNull();
  expect(labels.elements()[1]?.closest('[data-slot="composer-context-strip"]')).not.toBeNull();
  const editor = page.getByTestId("composer-editor");
  await editor.fill("Draft without a project");
  await expect.element(editor).toHaveTextContent("Draft without a project");
});

it("opens the desktop folder dialog from the draft and keeps typed text after choosing a folder", async () => {
  using _environment = installFakeEnvironment([], { extraProjects: [betaProject] });
  const previousBridge = window.desktopBridge;
  using _bridge = {
    [Symbol.dispose]: () => {
      if (previousBridge) window.desktopBridge = previousBridge;
      else delete window.desktopBridge;
    },
  };
  const pickFolder = vi.fn().mockResolvedValueOnce(null).mockResolvedValueOnce("/workspace/beta");
  window.desktopBridge = {
    pickFolder,
    getLocalEnvironmentBootstraps: () => [],
    getLocalEnvironmentEnabled: () => true,
    getWindowZoomFactor: () => 1,
    onQuitShortcut: () => () => {},
    onMenuAction: () => () => {},
  } as never;
  __setClientSettingsForTests({
    ...DEFAULT_CLIENT_SETTINGS,
    onboardingCompletedAt: "2026-01-01T00:00:00.000Z",
  });
  const draftId = DraftId.make("draft-native-picker");
  const store = useComposerDraftStore.getState();
  using _draft = { [Symbol.dispose]: () => store.clearDraftThread(draftId) };
  store.setProjectDraftThreadId(scopeProjectRef(ENVIRONMENT_ID, PROJECT_ID), draftId);
  store.setPrompt(draftId, "Keep my task");
  const router = getRouter(createMemoryHistory({ initialEntries: [`/draft/${draftId}`] }));
  await router.load();
  // AppRoot brings its own router.
  await using _app = await render(<AppRoot router={router} />, { router: false });

  const headline = page.getByRole("region", { name: "New thread" });
  const pickers = headline.getByRole("button", { name: "Choose a folder", exact: true });
  await expect.element(pickers.first()).toBeVisible();
  expect(pickers.elements()).toHaveLength(2);
  await pickers.first().click();
  expect(pickFolder).toHaveBeenCalledExactlyOnceWith({ initialPath: "/workspace/render" });
  expect(store.getDraftSession(draftId)?.projectId).toBe(PROJECT_ID);
  const footer = page.getByRole("button", { name: "Choose a folder", exact: true }).last();
  await footer.click();
  await expect.element(footer.getByText(betaProject.title, { exact: true })).toBeVisible();
  expect(store.getDraftSession(draftId)?.projectId).toBe(betaProject.id);
  expect(store.getComposerDraft(draftId)?.prompt).toBe("Keep my task");
});
