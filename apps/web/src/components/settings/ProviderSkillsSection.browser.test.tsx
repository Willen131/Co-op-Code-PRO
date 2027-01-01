import "~/index.css";
import { expect, it } from "vite-plus/test";
import { render } from "../../../test/render";
import { formatSkillLastUsedDate } from "../chat/skillManager.logic";
import { ProviderSkillUsageList } from "./ProviderSkillsSection";

it("shows refreshed usage and last-used times without exposing skill file actions", async () => {
  const lastUsedAt = "2026-12-20T12:30:00Z";
  const review = { key: "review", name: "review", displayName: "Review", enabled: true };
  await using screen = await render(
    <ProviderSkillUsageList
      skills={[
        { ...review, usageCount: 4, lastUsedAt },
        { key: "new", name: "New", enabled: false, usageCount: 0, lastUsedAt: null },
        { key: "legacy", name: "Legacy", enabled: true },
      ]}
    />,
  );
  await expect.element(screen.getByText("Review")).toBeVisible();
  await expect
    .element(screen.getByText(`4 uses · Last used ${formatSkillLastUsedDate(lastUsedAt, true)}`))
    .toBeVisible();
  await expect.element(screen.getByText("0 uses")).toBeVisible();
  await expect.element(screen.getByText("Legacy")).toBeVisible();
  await expect.element(screen.getByText("Disabled")).toBeVisible();
  expect(screen.container.querySelector("button, a, input")).toBeNull();
  await screen.rerender(
    <ProviderSkillUsageList skills={[{ ...review, usageCount: 5, lastUsedAt }]} />,
  );
  await expect
    .element(screen.getByText(`5 uses · Last used ${formatSkillLastUsedDate(lastUsedAt, true)}`))
    .toBeVisible();
  await expect.element(screen.getByText("Legacy")).not.toBeInTheDocument();
});
