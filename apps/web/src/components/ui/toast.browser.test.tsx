import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import { fakeTimers, render } from "../../../test/render";
import { AnchoredToastProvider, ToastProvider, toastManager } from "./toast";

describe("toastManager", () => {
  it("pauses a visible thread countdown during hover and keyboard focus", async () => {
    await using _screen = await render(
      <ToastProvider>
        <button type="button">Workspace</button>
      </ToastProvider>,
    );
    using _timers = fakeTimers();
    let opens = 0;
    toastManager.add({
      type: "warning",
      title: "Review needed",
      description: "Approve the pending change",
      timeout: 0,
      data: { kind: "approval", source: "Dev · Build", dismissAfterVisibleMs: 800 },
      actionProps: {
        children: "Open thread",
        onClick: () => {
          opens++;
        },
      },
    });
    const action = page.getByRole("button", { name: "Open thread" });
    await action.hover();
    await expect.element(page.getByText("Dev · Build")).toBeVisible();
    await vi.advanceTimersByTimeAsync(900);
    await expect.element(action).toBeVisible();
    (action.element() as HTMLButtonElement).focus();
    await page.getByRole("button", { name: "Workspace" }).hover();
    await vi.advanceTimersByTimeAsync(900);
    await expect.element(action).toHaveFocus();
    await action.click();
    expect(opens).toBe(1);
    await page.getByRole("button", { name: "Dismiss notification" }).click();
    await expect.element(action).not.toBeInTheDocument();
  });

  it("shows a toast added before any provider mounted", async () => {
    toastManager.add({ type: "info", title: "Raised before the first render" });

    await using _screen = await render(<ToastProvider>{null}</ToastProvider>);

    await expect.element(page.getByText("Raised before the first render")).toBeVisible();
  });

  it("exposes one Notifications landmark when both toast providers mount", async () => {
    await using _screen = await render(
      <ToastProvider>
        <AnchoredToastProvider>{null}</AnchoredToastProvider>
      </ToastProvider>,
    );

    const notifications = page.getByRole("region", { name: "Notifications" });
    await expect.element(notifications.first()).toBeInTheDocument();
    expect(
      notifications.elements(),
      "only the corner toast viewport should be a Notifications landmark",
    ).toHaveLength(1);
    await expect.element(notifications).toHaveAttribute("data-slot", "toast-viewport");

    const anchoredViewport = document.querySelector("[data-slot=toast-viewport-anchored]");
    expect(anchoredViewport).toHaveAttribute("aria-live", "polite");
  });
});
