import {
  EnvironmentId,
  RuntimeRequestId,
  ThreadId,
  type ProviderApprovalOption,
} from "@coop-code/contracts";
import { GTProvider } from "gt-react";
import { describe, expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";

import zhCN from "../../i18n/translations/zh-CN.json";
import { render } from "../../../test/render";
import { ComposerPendingApprovalActions } from "./ComposerPendingApprovalActions";

const translations = {
  "zh-CN": Object.fromEntries(
    Object.entries(zhCN).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
  ),
};

const threadRef = {
  environmentId: EnvironmentId.make("env-1"),
  threadId: ThreadId.make("thread-1"),
};
const requestId = RuntimeRequestId.make("req-approval-1");

const SESSION_OPTIONS: ReadonlyArray<ProviderApprovalOption> = [
  { decision: "cancel", label: "Cancel" },
  { decision: "decline", label: "Decline" },
  { decision: "acceptForSession", label: "Always allow this session" },
  { decision: "accept", label: "Allow once" },
];

const ONCE_OPTIONS: ReadonlyArray<ProviderApprovalOption> = [
  { decision: "cancel", label: "Cancel" },
  { decision: "decline", label: "Decline" },
  { decision: "accept", label: "Allow once" },
];

describe("ComposerPendingApprovalActions", () => {
  it.each([
    { label: "explicit local_approval SESSION options", options: SESSION_OPTIONS },
    { label: "omitted default options", options: undefined },
  ])("translates standard labels under zh-CN for $label", async ({ options }) => {
    const onRespondToApproval = vi.fn(async () => undefined);
    await using screen = await render(
      <GTProvider locale="zh-CN" translations={translations}>
        <ComposerPendingApprovalActions
          threadRef={threadRef}
          requestId={requestId}
          isResponding={false}
          canRespond
          options={options}
          onRespondToApproval={onRespondToApproval}
        />
      </GTProvider>,
    );

    await expect.element(screen.getByRole("button", { name: "拒绝", exact: true })).toBeVisible();
    await expect
      .element(screen.getByRole("button", { name: "允许一次", exact: true }))
      .toBeVisible();

    await screen.getByRole("button", { name: "拒绝", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "decline");

    await screen.getByRole("button", { name: "允许一次", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "accept");

    await screen.getByRole("button", { name: "更多审批选项", exact: true }).click();
    await expect.element(page.getByRole("menuitem", { name: "取消", exact: true })).toBeVisible();
    await expect
      .element(page.getByRole("menuitem", { name: "本次会话始终允许", exact: true }))
      .toBeVisible();

    await page.getByRole("menuitem", { name: "取消", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "cancel");

    await screen.getByRole("button", { name: "更多审批选项", exact: true }).click();
    await page.getByRole("menuitem", { name: "本次会话始终允许", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "acceptForSession");
  });

  it("preserves provider-authored custom labels and mismatched decision labels under zh-CN", async () => {
    const onRespondToApproval = vi.fn(async () => undefined);
    const customOptions: ReadonlyArray<ProviderApprovalOption> = [
      { decision: "cancel", label: "Abort Safari" },
      { decision: "decline", label: "Deny" },
      { decision: "acceptForSession", label: "Trust Safari today" },
      { decision: "acceptAlways", label: "Always allow Safari", warning: "Persists across runs" },
      { decision: "accept", label: "Cancel" },
    ];
    await using screen = await render(
      <GTProvider locale="zh-CN" translations={translations}>
        <ComposerPendingApprovalActions
          threadRef={threadRef}
          requestId={requestId}
          isResponding={false}
          canRespond
          options={customOptions}
          onRespondToApproval={onRespondToApproval}
        />
      </GTProvider>,
    );

    await expect.element(screen.getByRole("button", { name: "Deny", exact: true })).toBeVisible();
    // Standard string on a mismatched decision must not be translated as "取消".
    await expect.element(screen.getByRole("button", { name: "Cancel", exact: true })).toBeVisible();

    await screen.getByRole("button", { name: "更多审批选项", exact: true }).click();
    await expect
      .element(page.getByRole("menuitem", { name: "Abort Safari", exact: true }))
      .toBeVisible();
    await expect
      .element(page.getByRole("menuitem", { name: "Trust Safari today", exact: true }))
      .toBeVisible();
    await expect
      .element(page.getByRole("menuitem", { name: "Always allow Safari", exact: true }))
      .toBeVisible();

    await page.getByRole("menuitem", { name: "Always allow Safari", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "acceptAlways");
  });

  it("omits session grant for ONCE options and blocks actions when disabled or non-resumable", async () => {
    const onRespondToApproval = vi.fn(async () => undefined);
    const ui = (overrides?: {
      disabled?: boolean;
      isResponding?: boolean;
      canRespond?: boolean;
    }) => (
      <GTProvider locale="zh-CN" translations={translations}>
        <ComposerPendingApprovalActions
          threadRef={threadRef}
          requestId={requestId}
          isResponding={overrides?.isResponding ?? false}
          canRespond={overrides?.canRespond ?? true}
          disabled={overrides?.disabled}
          options={ONCE_OPTIONS}
          onRespondToApproval={onRespondToApproval}
        />
      </GTProvider>
    );
    await using screen = await render(ui());

    await screen.getByRole("button", { name: "更多审批选项", exact: true }).click();
    await expect.element(page.getByRole("menuitem", { name: "取消", exact: true })).toBeVisible();
    await expect
      .element(page.getByRole("menuitem", { name: "本次会话始终允许", exact: true }))
      .not.toBeInTheDocument();
    await page.getByRole("menuitem", { name: "取消", exact: true }).click();
    expect(onRespondToApproval).toHaveBeenLastCalledWith(requestId, "cancel");

    for (const blocked of [{ disabled: true }, { isResponding: true }, { canRespond: false }]) {
      await screen.rerender(ui(blocked));
      await expect
        .element(screen.getByRole("button", { name: "允许一次", exact: true }))
        .toBeDisabled();
      await expect
        .element(screen.getByRole("button", { name: "拒绝", exact: true }))
        .toBeDisabled();
      await expect
        .element(screen.getByRole("button", { name: "更多审批选项", exact: true }))
        .toBeDisabled();
    }
    expect(onRespondToApproval).toHaveBeenCalledTimes(1);
  });
});
