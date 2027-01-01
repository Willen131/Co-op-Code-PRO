import {
  EnvironmentId,
  ThreadId,
  TurnItemId,
  type OrchestrationV2TurnItem,
} from "@coop-code/contracts";
import * as DateTime from "effect/DateTime";
import { GTProvider } from "gt-react";
import { describe, expect, it } from "vite-plus/test";

import { render } from "../../../test/render";
import zhCN from "../../i18n/translations/zh-CN.json";
import { V2LifecycleRow } from "./V2LifecycleRow";

const translations = {
  "zh-CN": Object.fromEntries(
    Object.entries(zhCN).filter((entry): entry is [string, string] => typeof entry[1] === "string"),
  ),
};

type InterruptResult = Extract<OrchestrationV2TurnItem, { type: "run_interrupt_result" }>;

function interruptRow(
  interruptSource?: InterruptResult["interruptSource"],
  message = "",
  locale: "en" | "zh-CN" = "en",
) {
  return (
    <GTProvider locale={locale} translations={translations}>
      <V2LifecycleRow
        environmentId={EnvironmentId.make("env")}
        runs={[]}
        onOpenThread={() => undefined}
        item={{
          type: "run_interrupt_result",
          ...(interruptSource ? { interruptSource } : {}),
          message,
          id: TurnItemId.make("interrupt"),
          threadId: ThreadId.make("thread"),
          runId: null,
          nodeId: null,
          providerThreadId: null,
          providerTurnId: null,
          nativeItemRef: null,
          parentItemId: null,
          ordinal: 1,
          status: "interrupted",
          title: null,
          startedAt: null,
          completedAt: null,
          updatedAt: DateTime.makeUnsafe("2026-12-01T00:00:00Z"),
        }}
      />
    </GTProvider>
  );
}

describe("V2LifecycleRow interrupt results", () => {
  it.each([
    ["parent_cancel", "Cancelled by parent", "已由父任务取消"],
    ["budget_guard", "Stopped by budget limit", "达到预算上限已停止"],
    ["user", "Run interrupted", "运行已中断"],
    ["system", "Run interrupted", "运行已中断"],
    [undefined, "Run interrupted", "运行已中断"],
  ] as const)("renders a neutral divider for %s without a blank detail", async (source, en, zh) => {
    await using screen = await render(interruptRow(source, "  \n "));
    await expect.element(screen.getByText(en, { exact: true })).toBeVisible();
    expect(screen.container.textContent).toBe(en);
    expect(screen.container.querySelector("svg.lucide-circle-stop")).not.toBeNull();
    expect(screen.container.querySelector(".text-destructive")).toBeNull();

    await screen.rerender(interruptRow(source, "", "zh-CN"));
    await expect.element(screen.getByText(zh, { exact: true })).toBeVisible();
    expect(screen.container.textContent).toBe(zh);
  });

  it("keeps the provider detail alongside the source label", async () => {
    await using screen = await render(interruptRow("budget_guard", "Token quota reached"));
    expect(screen.container.textContent).toBe("Stopped by budget limit·\u00a0Token quota reached");
  });
});
