import { describe, expect, it } from "vite-plus/test";
import type { MessageResolver } from "../../i18n/messages";
import { localizeProviderErrorMessage } from "../../session-logic";

import {
  dismissThreadErrorBannerForSession,
  getThreadErrorBannerKey,
  getThreadErrorBannerMessage,
  isThreadErrorBannerDismissedForSession,
  shouldShowThreadErrorBanner,
} from "./ThreadErrorBanner";

describe("getThreadErrorBannerMessage", () => {
  it("extracts a readable nested message without trimming its whitespace", () => {
    const message =
      "  This model is not supported with a ChatGPT account.\nChoose another model.  ";
    const error = ` \n${JSON.stringify({ error: { message, code: "unsupported_model" } })}\t `;

    expect(getThreadErrorBannerMessage(error)).toBe(message);
  });

  it("keeps the diagnostics when the nested message is blank", () => {
    const error = JSON.stringify({ error: { message: " \n\t ", code: "unsupported_model" } });

    expect(getThreadErrorBannerMessage(error)).toBe(error);
  });

  it("localizes the managed Codex bare-400 diagnostic message through the message resolver", () => {
    const canonical =
      "OpenAI Token Sharing returned HTTP 400 after credential verification/refresh. This may be caused by high account concurrency or model channel restrictions; try lowering concurrency or signing in with the local Codex CLI.";
    const zh =
      "OpenAI Token Sharing 通道返回 400（凭据已核验/刷新仍被拒绝），可能是账号高频并发或模型通道限制，建议降低并发或改用本机 Codex CLI 登录。";
    const fakeResolve = (() => zh) as unknown as MessageResolver;
    expect(localizeProviderErrorMessage(canonical, fakeResolve)).toBe(zh);
    expect(localizeProviderErrorMessage("Other provider error", fakeResolve)).toBe(
      "Other provider error",
    );
  });
});

describe("ThreadErrorBanner", () => {
  it("reappears for different diagnostics with the same headline on the same thread", () => {
    const firstError = JSON.stringify({ error: { message: "Turn failed", code: "first" } });
    const secondError = JSON.stringify({ error: { message: "Turn failed", code: "second" } });
    const dismissedKey = getThreadErrorBannerKey("env:thread-b", firstError);
    dismissThreadErrorBannerForSession(dismissedKey);
    const newErrorKey = getThreadErrorBannerKey("env:thread-b", secondError);

    expect(isThreadErrorBannerDismissedForSession(dismissedKey)).toBe(true);
    expect(isThreadErrorBannerDismissedForSession(newErrorKey)).toBe(false);
    expect(
      shouldShowThreadErrorBanner(
        "env:thread-b",
        secondError,
        isThreadErrorBannerDismissedForSession(newErrorKey),
      ),
    ).toBe(true);
  });

  it("reappears when a later run fails with the same error on the same thread", () => {
    const error = "Turn failed";
    const dismissedKey = getThreadErrorBannerKey("env:thread-c", error, "run-a");
    dismissThreadErrorBannerForSession(dismissedKey);
    const laterRunKey = getThreadErrorBannerKey("env:thread-c", error, "run-b");

    expect(isThreadErrorBannerDismissedForSession(dismissedKey)).toBe(true);
    expect(isThreadErrorBannerDismissedForSession(laterRunKey)).toBe(false);
    expect(
      shouldShowThreadErrorBanner(
        "env:thread-c",
        error,
        isThreadErrorBannerDismissedForSession(laterRunKey),
      ),
    ).toBe(true);
  });
});
