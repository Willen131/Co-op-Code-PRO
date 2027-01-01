import { rankComposerModelMentions } from "@coop-code/client-runtime/composer-model-mentions";
import {
  rankModelPickerSearch,
  type ModelPickerSearchableModel,
} from "@coop-code/client-runtime/model-search";
import type { ProviderInstanceId } from "@coop-code/contracts";

import { m, type MessageResolver } from "../../i18n/messages";
import { PROVIDER_SETUP_MESSAGES } from "../../i18n/providerSetupMessages";
import { isProviderInstancePickerReady, type ProviderInstanceEntry } from "../../providerInstances";
import { isModelCapabilitiesUnprobed } from "../../providerModels";
import type { ComposerCommandItem } from "./ComposerCommandMenu";
import { getDisplayModelName, type ModelEsque } from "./providerIconUtils";

type ComposerModelItem = Extract<ComposerCommandItem, { type: "model" }>;
const DELEGATION_MODEL_RESULT_LIMIT = 24;

export function matchComposerModelItems(input: {
  readonly instanceEntries: ReadonlyArray<ProviderInstanceEntry>;
  readonly modelOptionsByInstance: ReadonlyMap<ProviderInstanceId, ReadonlyArray<ModelEsque>>;
  readonly query: string;
  readonly delegation?: boolean;
  readonly resolve?: MessageResolver;
}): ComposerModelItem[] {
  const candidates: Array<{ entry: ProviderInstanceEntry; option: ModelEsque }> = [];
  for (const entry of input.instanceEntries) {
    if (!isProviderInstancePickerReady(entry)) continue;
    for (const option of input.modelOptionsByInstance.get(entry.instanceId) ?? []) {
      if (option.isUnavailable || (option.isLegacy && (!input.delegation || !input.query))) {
        continue;
      }
      candidates.push({ entry, option });
    }
  }

  const searchable = ({
    entry,
    option,
  }: (typeof candidates)[number]): ModelPickerSearchableModel => ({
    name: option.name,
    ...(option.shortName ? { shortName: option.shortName } : {}),
    ...(option.subProvider ? { subProvider: option.subProvider } : {}),
    driverKind: entry.driverKind,
    providerDisplayName: entry.displayName,
  });
  const matches = input.delegation
    ? rankModelPickerSearch(candidates, input.query, (candidate) => ({
        ...searchable(candidate),
        shortName: [candidate.option.shortName, candidate.option.slug].filter(Boolean).join(" "),
      })).slice(0, DELEGATION_MODEL_RESULT_LIMIT)
    : rankComposerModelMentions(candidates, input.query, searchable);
  const resolve = input.resolve ?? m;
  return matches.map(({ entry, option }) => {
    const baseDescription =
      input.delegation && option.subProvider
        ? `${entry.displayName} · ${option.subProvider}`
        : (option.subProvider ?? entry.displayName);
    const description = isModelCapabilitiesUnprobed(entry.models, option.slug, entry.driverKind)
      ? `${baseDescription} · ${resolve(PROVIDER_SETUP_MESSAGES.optionsLoadOnSwitch)}`
      : baseDescription;
    return {
      id: `model:${entry.instanceId}:${option.slug}`,
      type: "model",
      instanceId: entry.instanceId,
      model: option.slug,
      driverKind: entry.driverKind,
      providerDisplayName: entry.displayName,
      acpRegistryAgentId: entry.acpRegistryAgentId,
      acpRegistryIconUrl: entry.acpRegistryIconUrl,
      label: getDisplayModelName(option),
      description,
    };
  });
}
