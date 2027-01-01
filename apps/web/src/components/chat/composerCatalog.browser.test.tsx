import {
  EnvironmentId,
  ProviderDriverKind,
  ProviderInstanceId,
  type ServerProvider,
  ThreadId,
} from "@coop-code/contracts";
import { DEFAULT_UNIFIED_SETTINGS } from "@coop-code/contracts/settings";
import { createModelSelection } from "@coop-code/shared/model";
import { expect, it } from "vite-plus/test";
import { render } from "../../../test/render";
import {
  deriveEffectiveComposerModelState,
  useComposerDraftModelState,
  useComposerDraftStore,
} from "../../composerDraftStore";
import { ComposerEffortColumn } from "./ComposerModelEffort";
import { reconcileComposerCatalog } from "./composerCatalog";
import { getComposerProviderState, resolveComposerTraitsInput } from "./composerProviderState";

const instanceId = ProviderInstanceId.make("antigravity_work");
const provider = ProviderDriverKind.make("antigravity");
const model = "gemini-4-carbon";
const threadRef = {
  environmentId: EnvironmentId.make("remote"),
  threadId: ThreadId.make("carbon-test"),
};

function snapshot(levels: string[]): ServerProvider {
  return {
    instanceId,
    driver: provider,
    enabled: true,
    installed: true,
    version: null,
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-01-01T00:00:00.000Z",
    models: [
      {
        slug: model,
        name: "Carbon",
        isCustom: false,
        capabilitiesProbed: true,
        capabilities: {
          optionDescriptors: [
            {
              type: "select",
              id: "thought_level",
              label: "Thinking",
              role: "reasoning",
              currentValue: "medium",
              options: levels.map((id) => ({ id, label: id })),
            },
          ],
        },
      },
    ],
    slashCommands: [],
    skills: [],
  };
}

function Picker({ catalog, savedModel = model }: { catalog: ServerProvider; savedModel?: string }) {
  const draft = useComposerDraftModelState(threadRef);
  const state = deriveEffectiveComposerModelState({
    draft,
    threadStarted: true,
    providers: [catalog],
    selectedProvider: provider,
    selectedInstanceId: instanceId,
    threadModelSelection: createModelSelection(instanceId, savedModel),
    projectModelSelection: null,
    settings: DEFAULT_UNIFIED_SETTINGS,
  });
  const input = {
    provider,
    model: state.selectedModel,
    models: catalog.models,
    modelOptions: state.modelOptions?.[instanceId],
  };
  const traits = resolveComposerTraitsInput({
    ...input,
    threadRef,
    instanceId,
    promptUltrathink: "none",
    onPromptEdit: () => {},
  });
  const dispatch = getComposerProviderState(input).modelOptionsForDispatch;
  return (
    <div data-model-picker-effort>
      {traits && <ComposerEffortColumn traits={traits} />}
      <output>{dispatch?.find((item) => item.id === "thought_level")?.value}</output>
    </div>
  );
}

it("opens a saved agy tier and changes it on the base model", async () => {
  const before = useComposerDraftStore.getState();
  try {
    const catalog = snapshot(["low", "medium", "high"]);
    await using screen = await render(<Picker catalog={catalog} savedModel={model + "-high"} />, {
      router: false,
    });
    await expect
      .element(screen.getByRole("radio", { name: /^high/i }))
      .toHaveAttribute("aria-checked", "true");
    await expect.element(screen.getByRole("status")).toHaveTextContent("high");
    const low = screen.getByRole("radio", { name: /^low/i });
    await low.click();
    await expect.element(low).toHaveAttribute("aria-checked", "true");
    await expect.element(screen.getByRole("status")).toHaveTextContent("low");
    const draft = useComposerDraftStore.getState().getComposerDraft(threadRef);
    expect(draft?.modelSelectionByProvider[instanceId]).toEqual(
      createModelSelection(instanceId, model, [{ id: "thought_level", value: "low" }]),
    );
  } finally {
    useComposerDraftStore.setState(before);
  }
});

it("updates the open effort picker, dispatch and per-instance memory on a live capability change", async () => {
  const before = useComposerDraftStore.getState();
  const selection = createModelSelection(instanceId, model, [
    { id: "thought_level", value: "xhigh" },
  ]);
  const other = ProviderInstanceId.make("antigravity_other");
  try {
    before.setModelSelection(threadRef, selection, { explicit: true });
    before.setStickyModelSelection(selection);
    before.setStickyModelSelection({ ...selection, instanceId: other });
    const levels = ["low", "medium", "high"];
    const full = snapshot([...levels, "xhigh"]);
    await using screen = await render(<Picker catalog={full} />, { router: false });
    await expect
      .element(screen.getByRole("radio", { name: /^xhigh/i }))
      .toHaveAttribute("aria-checked", "true");
    const reduced = snapshot(levels);
    await screen.rerender(<Picker catalog={reduced} />);
    await expect.element(screen.getByRole("radio")).toHaveLength(3);
    await expect
      .element(screen.getByRole("radio", { name: /^high/i }))
      .toHaveAttribute("aria-checked", "true");
    await expect.element(screen.getByRole("status")).toHaveTextContent("high");
    reconcileComposerCatalog([reduced], threadRef);
    const state = useComposerDraftStore.getState();
    const expected = [{ id: "thought_level", value: "high" }];
    expect(
      state.getComposerDraft(threadRef)?.modelSelectionByProvider[instanceId]?.options,
    ).toEqual(expected);
    expect(state.stickyModelSelectionByProvider[instanceId]?.options).toEqual(expected);
    expect(state.stickyOptionsByModelByProvider[instanceId]?.[model]).toEqual(expected);
    expect(state.stickyOptionsByModelByProvider[other]?.[model]).toEqual(selection.options);
    expect(state.stickyActiveProvider).toBe(other);
    reconcileComposerCatalog([reduced], threadRef);
    expect(useComposerDraftStore.getState()).toBe(state);
  } finally {
    useComposerDraftStore.setState(before);
  }
});
