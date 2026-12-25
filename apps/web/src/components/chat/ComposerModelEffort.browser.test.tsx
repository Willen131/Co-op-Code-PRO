import {
  ProviderDriverKind,
  ProviderInstanceId,
  type ProviderOptionSelection,
  type ServerProviderModel,
} from "@coop-code/contracts";
import { createModelCapabilities } from "@coop-code/shared/model";
import { useState } from "react";
import { expect, it } from "vite-plus/test";
import { page, userEvent } from "vite-plus/test/browser";

import { render } from "../../../test/render";
import {
  ComposerEffortColumn,
  ComposerEffortSlider,
  describeComposerEffort,
} from "./ComposerModelEffort";
import type { TraitsSelectionInput } from "./TraitsPicker";

// Shaped like Devin over ACP: its session mode comes first, and its reasoning id is its own.
const models: ReadonlyArray<ServerProviderModel> = [
  {
    slug: "fusion",
    name: "Fusion (Claude Opus 5.5 Medium + SWE-2 High)",
    isCustom: false,
    capabilities: createModelCapabilities({
      optionDescriptors: [
        {
          id: "mode",
          label: "Session Mode",
          type: "select",
          currentValue: "bypass",
          options: [
            { id: "code", label: "Code" },
            { id: "plan", label: "Plan" },
            { id: "bypass", label: "Bypass Permissions" },
          ],
        },
        {
          id: "thought_level",
          label: "Thinking",
          type: "select",
          role: "reasoning",
          currentValue: "medium",
          options: [
            { id: "low", label: "Low" },
            { id: "medium", label: "Medium", isDefault: true },
            { id: "high", label: "High" },
          ],
        },
        {
          id: "speed",
          label: "Speed",
          type: "select",
          currentValue: "standard",
          options: [
            { id: "standard", label: "Standard" },
            { id: "flex", label: "Flex" },
            { id: "fast", label: "Fast" },
          ],
        },
        {
          id: "serviceTier",
          label: "Service tier",
          type: "select",
          currentValue: "standard",
          options: [
            { id: "standard", label: "Standard" },
            { id: "flex", label: "Flex" },
            { id: "fast", label: "Fast" },
          ],
        },
        { id: "auto_approve", label: "Auto-approve tools", type: "boolean", currentValue: false },
      ],
    }),
  },
];

function traitsInput(
  modelOptions: ReadonlyArray<ProviderOptionSelection>,
  onModelOptionsChange: (next: ReadonlyArray<ProviderOptionSelection> | undefined) => void,
): TraitsSelectionInput {
  return {
    provider: ProviderDriverKind.make("acpRegistry"),
    instanceId: ProviderInstanceId.make("devin"),
    models,
    model: "fusion",
    modelOptions,
    onModelOptionsChange,
  };
}

function Column() {
  const [options, setOptions] = useState<ReadonlyArray<ProviderOptionSelection>>([]);
  const traits = traitsInput(options, (next) => setOptions(next ?? []));
  return (
    <>
      <div data-model-picker-effort>
        <ComposerEffortColumn traits={traits} />
      </div>
      <p role="status">{describeComposerEffort(traits, "bars", "sm").suffix}</p>
    </>
  );
}

it("draws an agent's reasoning as bars and keeps its mode out of the levels", async () => {
  await using screen = await render(<Column />, { router: false }); // no routes involved
  const status = screen.getByRole("status");
  expect(status.element().querySelector("[data-composer-effort-glyph]")).not.toBeNull();
  await expect.element(status).toHaveTextContent("");

  const levels = screen.getByRole("radiogroup", { name: "Thinking" });
  await expect.element(levels.getByRole("radio")).toHaveLength(3);
  await expect.element(screen.getByRole("radio", { name: "Plan" })).not.toBeInTheDocument();

  // Up and Down walk from the levels through the option rows without opening their menus.
  await userEvent.tab();
  await expect.element(screen.getByRole("radio", { name: /^Medium/ })).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}{ArrowDown}{ArrowDown}");
  const speed = screen.getByRole("button", { name: "Speed: Standard" });
  await expect.element(speed).toHaveFocus();
  await expect.element(page.getByRole("menuitemradio")).not.toBeInTheDocument();
  await userEvent.keyboard("{ArrowRight}");
  await expect.element(page.getByRole("menuitemradio", { name: "Standard" })).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}");
  await expect.element(page.getByRole("menuitemradio")).not.toBeInTheDocument();
  await expect.element(speed).toHaveFocus();

  await userEvent.click(screen.getByText("Auto-approve tools"));
  await expect
    .element(screen.getByRole("switch", { name: "Auto-approve tools" }))
    .toHaveAttribute("aria-checked", "true");

  await userEvent.click(screen.getByRole("button", { name: "Session Mode: Bypass Permissions" }));
  await userEvent.click(page.getByRole("menuitemradio", { name: "Plan" }));
  await expect
    .element(screen.getByRole("button", { name: "Session Mode: Plan" }))
    .toBeInTheDocument();
  await expect.element(page.getByRole("menuitemradio")).not.toBeInTheDocument();
});

it("changes the active model's reasoning option with the Codex reasoning popover", async () => {
  const ultraModels: ReadonlyArray<ServerProviderModel> = models.map((entry) => ({
    ...entry,
    capabilities: createModelCapabilities({
      optionDescriptors:
        entry.capabilities?.optionDescriptors?.map((descriptor) =>
          descriptor.id === "thought_level" && descriptor.type === "select"
            ? {
                ...descriptor,
                options: [...descriptor.options, { id: "ultra", label: "Ultra" }],
              }
            : descriptor,
        ) ?? [],
    }),
  }));
  function Bars() {
    const [options, setOptions] = useState<ReadonlyArray<ProviderOptionSelection>>([]);
    const input: TraitsSelectionInput = {
      ...traitsInput(options, (next) => setOptions(next ?? [])),
      models: ultraModels,
    };
    const effort = describeComposerEffort(input, "bars", "sm", undefined, true);
    const labelEffort = describeComposerEffort(input, "label", "sm", undefined, false, true);
    return (
      <>
        {effort.slider && (
          <ComposerEffortSlider
            input={input}
            descriptor={effort.slider}
            size="sm"
            disabled={false}
          />
        )}
        <p role="status">{labelEffort.suffix}</p>
      </>
    );
  }
  await using screen = await render(<Bars />, { router: false }); // Only composer controls are involved.
  await userEvent.click(screen.getByRole("button", { name: "Thinking: Medium" }));
  const slider = page.getByRole("slider", { name: "Thinking" });
  await expect.element(slider).toHaveAttribute("aria-valuetext", "Medium");
  expect(document.querySelector("[data-codex-reasoning-popover] canvas")).not.toBeNull();

  const fast = page.getByRole("button", { name: "Toggle fast mode" });
  await userEvent.click(fast);
  await expect.element(fast).toHaveAttribute("aria-pressed", "true");
  await expect.element(fast).toHaveAttribute("data-fast-state", "standard");

  (slider.element() as HTMLElement).focus();
  await userEvent.keyboard("{ArrowRight}{ArrowRight}");
  await expect.element(slider).toHaveAttribute("aria-valuetext", "Ultra");
  await expect.element(fast).toHaveAttribute("data-fast-state", "ultra");
  await expect.element(page.getByText("Uses quota faster")).toBeVisible();
  expect(
    screen
      .getByRole("status")
      .element()
      .querySelector('[data-composer-effort-tail][data-ultra="true"]'),
  ).not.toBeNull();

  await userEvent.click(page.getByRole("button", { name: "Reset reasoning effort" }));
  await expect.element(slider).toHaveAttribute("aria-valuetext", "Medium");
  await expect.element(fast).toHaveAttribute("aria-pressed", "false");
  await userEvent.keyboard("{Escape}");
  await expect.element(screen.getByRole("button", { name: "Thinking: Medium" })).toBeVisible();
});

it("renders three-state effort copy in ComposerEffortColumn", async () => {
  const triStateModels: ReadonlyArray<ServerProviderModel> = [
    ...models,
    {
      slug: "probed-empty",
      name: "Probed Empty",
      isCustom: false,
      capabilitiesProbed: true,
      capabilities: createModelCapabilities({ optionDescriptors: [] }),
    },
    {
      slug: "native-empty",
      name: "Native Empty",
      isCustom: false,
      capabilities: createModelCapabilities({ optionDescriptors: [] }),
    },
    {
      slug: "unprobed-acp",
      name: "Unprobed ACP",
      isCustom: false,
      capabilitiesProbed: false,
      capabilities: null,
    },
  ];
  const makeColumn = (model: string) => (
    <div data-model-picker-effort>
      <ComposerEffortColumn
        traits={{
          provider: ProviderDriverKind.make("acpRegistry"),
          instanceId: ProviderInstanceId.make("devin"),
          models: triStateModels,
          model,
          modelOptions: [],
          onModelOptionsChange: () => {},
        }}
      />
    </div>
  );

  await using screen = await render(makeColumn("fusion"), { router: false }); // No routes involved.
  await expect.element(screen.getByRole("radiogroup", { name: "Thinking" })).toBeVisible();
  await expect.element(screen.getByText("No effort levels")).not.toBeInTheDocument();
  await expect.element(screen.getByText("Options load on switch")).not.toBeInTheDocument();

  await screen.rerender(makeColumn("probed-empty"));
  await expect.element(screen.getByText("No effort levels")).toBeVisible();
  await expect.element(screen.getByText("Options load on switch")).not.toBeInTheDocument();

  await screen.rerender(makeColumn("native-empty"));
  await expect.element(screen.getByText("No effort levels")).toBeVisible();
  await expect.element(screen.getByText("Options load on switch")).not.toBeInTheDocument();

  await screen.rerender(makeColumn("unprobed-acp"));
  await expect.element(screen.getByText("Options load on switch")).toBeVisible();
  await expect.element(screen.getByText("No effort levels")).not.toBeInTheDocument();
  await expect.element(screen.getByText("No reasoning")).not.toBeInTheDocument();
});
