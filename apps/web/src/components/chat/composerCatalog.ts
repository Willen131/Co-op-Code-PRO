import type { ScopedThreadRef, ServerProvider, ServerProviderModel } from "@coop-code/contracts";
import { createModelSelection } from "@coop-code/shared/model";
import { resolveComposerDraftKey, useComposerDraftStore } from "../../composerDraftStore";
import { reconcileThoughtLevel } from "../../acpModelSelection";

type DraftState = ReturnType<typeof useComposerDraftStore.getState>;
type Picks = DraftState["stickyModelSelectionByProvider"];

function reconcilePick(picks: Picks, provider: ServerProvider, model: ServerProviderModel): Picks {
  const pick = picks[provider.instanceId];
  if (!pick?.options || pick.model !== model.slug) return picks;
  const options = reconcileThoughtLevel(
    pick.options,
    model.capabilities?.optionDescriptors,
    model.capabilitiesProbed,
    provider.driver,
  );
  return options === pick.options
    ? picks
    : {
        ...picks,
        [provider.instanceId]: createModelSelection(provider.instanceId, model.slug, options),
      };
}

/** A snapshot only revises the exact models it names. Missing rows can still be loading. */
export function reconcileComposerCatalog(
  providers: ReadonlyArray<ServerProvider>,
  ref: ScopedThreadRef | null,
) {
  const state = useComposerDraftStore.getState();
  const key = ref && resolveComposerDraftKey(state, ref);
  const draft = key ? state.draftsByThreadKey[key] : undefined;
  let picks = draft?.modelSelectionByProvider;
  let sticky = state.stickyModelSelectionByProvider;
  let memory = state.stickyOptionsByModelByProvider;
  for (const provider of providers) {
    if (provider.driver !== "antigravity" && provider.driver !== "acpRegistry") continue;
    const { instanceId } = provider;
    const before = memory[instanceId];
    if (!before && !sticky[instanceId] && !picks?.[instanceId]) continue;
    let remembered = before;
    for (const model of provider.models) {
      if (model.isCustom) continue;
      sticky = reconcilePick(sticky, provider, model);
      if (picks) picks = reconcilePick(picks, provider, model);
      const options = before && Object.hasOwn(before, model.slug) ? before[model.slug] : undefined;
      if (!options) continue;
      const next = reconcileThoughtLevel(
        options,
        model.capabilities?.optionDescriptors,
        model.capabilitiesProbed,
        provider.driver,
      );
      if (next === options) continue;
      if (!remembered || remembered === before) remembered = { ...before };
      if (next) remembered[model.slug] = next;
      else delete remembered[model.slug];
    }
    if (remembered && remembered !== before) {
      if (memory === state.stickyOptionsByModelByProvider)
        memory = { ...state.stickyOptionsByModelByProvider };
      memory[instanceId] = remembered;
    }
  }
  if (
    picks === draft?.modelSelectionByProvider &&
    sticky === state.stickyModelSelectionByProvider &&
    memory === state.stickyOptionsByModelByProvider
  )
    return;
  useComposerDraftStore.setState({
    stickyModelSelectionByProvider: sticky,
    stickyOptionsByModelByProvider: memory,
    ...(key &&
      draft &&
      picks &&
      picks !== draft.modelSelectionByProvider && {
        draftsByThreadKey: {
          ...state.draftsByThreadKey,
          [key]: { ...draft, modelSelectionByProvider: picks },
        },
      }),
  });
}
