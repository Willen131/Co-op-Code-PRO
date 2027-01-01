import { DEFAULT_UNIFIED_SETTINGS, EnvironmentId } from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { act, render } from "../../../test/render";
import { QuotaFallbackChainSection } from "./QuotaFallbackChainSection";

it("ignores IME composing Enter in the quota cooldown input", async () => {
  const onUpdate = vi.fn();
  await using _screen = await render(
    <QuotaFallbackChainSection
      environmentId={EnvironmentId.make("local")}
      settings={DEFAULT_UNIFIED_SETTINGS}
      providers={[]}
      instanceEntries={[]}
      enabledInstanceIds={new Set()}
      defaultCandidate={null}
      canWrite
      onUpdate={onUpdate}
    />,
  );
  const input = page.getByRole("spinbutton", { name: "Quota cooldown minutes" });
  await input.fill("45");

  for (const composition of [
    { isComposing: true, keyCode: 13 },
    { isComposing: false, keyCode: 229 },
  ]) {
    const event = new KeyboardEvent("keydown", {
      key: "Enter",
      bubbles: true,
      cancelable: true,
      ...composition,
    });
    await act(() => input.element().dispatchEvent(event));
    expect(event.defaultPrevented, JSON.stringify(composition)).toBe(false);
    expect(onUpdate).not.toHaveBeenCalled();
  }

  await userEvent.keyboard("{Enter}");
  expect(onUpdate).toHaveBeenCalledWith({ quotaCooldownMinutes: 45 });
});
