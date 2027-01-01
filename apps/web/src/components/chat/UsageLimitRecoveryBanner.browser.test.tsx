import { type OrchestrationV2LimitRecoveryUpdate, RunId } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import "~/index.css";

import { act, render } from "../../../test/render";
import { ComposerBannerStack } from "./ComposerBannerStack";
import { usageLimitRecoveryBannerItem } from "./UsageLimitRecoveryBanner";

function deferred<T = void>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

it("isolates Saving... and aria-busy to the clicked recovery button", async () => {
  const stoppedAt = "2099-10-20T12:00:00.000Z";
  const resetAt = "2099-10-20T13:00:00.000Z";
  const resumeGate = deferred();
  const snoozeGate = deferred();
  const onChange = vi.fn(async (update: OrchestrationV2LimitRecoveryUpdate) => {
    if (update.autoResume !== undefined) await resumeGate.promise;
    if (update.snooze !== undefined) await snoozeGate.promise;
  });

  const item = usageLimitRecoveryBannerItem({
    runId: RunId.make("run-iso"),
    errorCode: null,
    resetAt,
    stoppedAt,
    settled: false,
    requestPending: false,
    snoozedUntil: null,
    recovery: null,
    timestampFormat: "24-hour",
    onChange,
  });

  await using _screen = await render(<ComposerBannerStack items={[item]} />);

  const resumeButton = page.getByRole("button", { name: "Resume at reset" });
  const snoozeButton = page.getByRole("button", { name: "Snooze until reset" });
  await expect.element(resumeButton).toBeEnabled();
  await expect.element(snoozeButton).toBeEnabled();

  await resumeButton.click();
  await expect
    .element(page.getByRole("button", { name: "Saving..." }))
    .toHaveAttribute("aria-busy", "true");
  await expect.element(snoozeButton).toBeVisible();
  await expect.element(snoozeButton).toBeDisabled();
  expect(snoozeButton.element().getAttribute("aria-busy")).toBeNull();
  expect(onChange).toHaveBeenCalledTimes(1);

  await act(async () => {
    resumeGate.resolve();
    await Promise.resolve();
  });
  await expect.element(snoozeButton).toBeEnabled();

  await snoozeButton.click();
  await expect
    .element(page.getByRole("button", { name: "Saving..." }))
    .toHaveAttribute("aria-busy", "true");
  await expect.element(resumeButton).toBeVisible();
  await expect.element(resumeButton).toBeDisabled();
  expect(resumeButton.element().getAttribute("aria-busy")).toBeNull();

  await act(async () => {
    snoozeGate.resolve();
    await Promise.resolve();
  });
  await expect.element(resumeButton).toBeEnabled();
  await expect.element(snoozeButton).toBeEnabled();
});

it("disables enabling recovery actions once the reset deadline has passed", async () => {
  const item = usageLimitRecoveryBannerItem({
    runId: RunId.make("run-expired"),
    errorCode: null,
    resetAt: "2020-10-20T12:05:00.000Z",
    stoppedAt: "2020-10-20T12:00:00.000Z",
    settled: false,
    requestPending: false,
    snoozedUntil: null,
    recovery: null,
    timestampFormat: "24-hour",
    onChange: async () => {},
  });

  await using _screen = await render(<ComposerBannerStack items={[item]} />);

  await expect
    .element(page.getByText("The reset time has passed. Retry the thread manually."))
    .toBeVisible();
  await expect.element(page.getByRole("button", { name: "Resume at reset" })).toBeDisabled();
  await expect.element(page.getByRole("button", { name: "Snooze until reset" })).toBeDisabled();
});
