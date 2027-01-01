import {
  DEFAULT_USAGE_MONITOR_SETTINGS,
  type UsageMonitorSettingsPatch,
} from "@coop-code/contracts";
import { expect, it, vi } from "vite-plus/test";
import { page } from "vite-plus/test/browser";
import "~/index.css";
import { render } from "../../../test/render";
import { UsageProviderPicker } from "./UsageProviderPicker";

it("offers unconfigured API providers and adds a provider without enabling its queries", async () => {
  const config = {
    ...DEFAULT_USAGE_MONITOR_SETTINGS,
    apiAdded: { ...DEFAULT_USAGE_MONITOR_SETTINGS.apiAdded, openai: true },
  };
  const onAdd = vi.fn(async () => true);
  const onClose = vi.fn();
  await using _screen = await render(
    <UsageProviderPicker
      tier="api"
      config={config}
      pending={false}
      onAdd={onAdd}
      onClose={onClose}
    />,
  );
  await page.getByRole("combobox", { name: "Search or choose a provider" }).click();
  await expect
    .element(page.getByRole("option", { name: "OpenAI", exact: true }))
    .not.toBeInTheDocument();
  await expect.element(page.getByRole("option", { name: "Google Gemini API" })).toBeVisible();
  await page.getByRole("option", { name: "Anthropic" }).click();
  await page.getByRole("button", { name: "Add usage provider" }).click();
  await vi.waitFor(() => {
    expect(onClose).toHaveBeenCalledOnce();
    expect(onAdd).toHaveBeenCalledExactlyOnceWith({ apiAdded: { anthropic: true } });
  });
});

it("shows both GLM API dashboards while typing and clears a selection when the query changes", async () => {
  const onAdd = vi.fn(async (_patch: UsageMonitorSettingsPatch) => true);
  await using _screen = await render(
    <UsageProviderPicker
      tier="api"
      config={DEFAULT_USAGE_MONITOR_SETTINGS}
      pending={false}
      onAdd={onAdd}
      onClose={() => {}}
    />,
  );
  const search = page.getByRole("combobox", { name: "Search or choose a provider" });
  const zhipu = page.getByRole("option", { name: "Zhipu GLM API" });
  const zai = page.getByRole("option", { name: "Z.ai GLM API" });
  await search.fill("gLm");
  await expect.element(zhipu).toBeVisible();
  await expect.element(zai).toBeVisible();
  await expect.element(page.getByRole("option", { name: "Anthropic" })).not.toBeInTheDocument();
  await zhipu.click();
  const add = page.getByRole("button", { name: "Add usage provider" });
  await expect.element(add).toBeEnabled();
  await search.fill("unmatched-provider");
  await expect.element(page.getByText("No matching providers")).toBeVisible();
  await expect
    .element(page.getByRole("button", { name: "Add usage provider", includeHidden: true }))
    .toBeDisabled();
  await search.fill("GLM");
  await zai.click();
  await add.click();
  await vi.waitFor(() =>
    expect(onAdd).toHaveBeenCalledExactlyOnceWith({
      dashboards: {
        "dashboard-api-zai": {
          tier: "api",
          label: "Z.ai GLM API",
          url: "https://z.ai/manage-apikey/billing",
        },
      },
    }),
  );
});

it("allows a custom subscription dashboard and rejects URLs with credentials", async () => {
  const onAdd = vi.fn(async (_patch: UsageMonitorSettingsPatch) => true);
  await using _screen = await render(
    <UsageProviderPicker
      tier="subscription"
      config={DEFAULT_USAGE_MONITOR_SETTINGS}
      pending={false}
      onAdd={onAdd}
      onClose={() => {}}
    />,
  );
  await page.getByRole("combobox", { name: "Search or choose a provider" }).fill("Custom");
  await page.getByRole("option", { name: "Custom dashboard" }).click();
  await page.getByRole("textbox", { name: "Provider name" }).fill("Example AI");
  const url = page.getByRole("textbox", { name: "Dashboard URL" });
  await url.fill("https://example.test/?token=test");
  const add = page.getByRole("button", { name: "Add usage provider" });
  await add.click();
  await expect
    .element(page.getByRole("alert"))
    .toHaveTextContent("Enter an HTTPS dashboard URL without credentials.");
  expect(onAdd).not.toHaveBeenCalled();
  await url.fill("https://example.test");
  await add.click();
  await vi.waitFor(() => expect(onAdd).toHaveBeenCalledOnce());
  const entries = Object.entries(onAdd.mock.calls[0]?.[0].dashboards ?? {});
  expect(entries).toHaveLength(1);
  expect(entries[0]?.[0]).toMatch(/^dashboard-custom-/u);
  expect(entries[0]?.[1]).toEqual({
    tier: "subscription",
    label: "Example AI",
    url: "https://example.test/",
  });
});
