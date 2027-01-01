import {
  AntigravitySettings,
  ClaudeSettings,
  CodexSettings,
  isProviderDriverKind,
  ProviderDriverKind,
} from "@coop-code/contracts";
import { acpRegistryClient } from "@coop-code/provider-acp-registry/client";

export {
  CURATED_ACP_PRESETS,
  CURATED_ACP_PRESET_AGENT_IDS,
  getCuratedAcpPreset,
  getNativeDriverCategories,
  getNativeDriverSearchKeywords,
  type CuratedAcpPreset,
  type ProviderCatalogCategory,
} from "@coop-code/provider-acp-registry/client";
import { makeProviderClientRegistry } from "@coop-code/provider-core/client";
import { modelShortName } from "@coop-code/provider-core/modelShortName";
import { cursorClient } from "@coop-code/provider-cursor/client";
import { fxClient } from "@coop-code/provider-fx/client";
import { grokClient } from "@coop-code/provider-grok/client";
import { kiroClient } from "@coop-code/provider-kiro/client";
import { museClient } from "@coop-code/provider-muse/client";
import { openCodeClient } from "@coop-code/provider-opencode/client";
import { piClient } from "@coop-code/provider-pi/client";

export const providerClients = makeProviderClientRegistry([
  {
    driverKind: ProviderDriverKind.make("codex"),
    label: "Codex",
    modelFamilies: ["GPT-", "GPT "],
    acpRegistryAgentIds: ["codex-acp"],
    settingsSchema: CodexSettings,
  },
  {
    driverKind: ProviderDriverKind.make("claudeAgent"),
    // oxlint-disable-next-line coop/no-untranslated-copy -- The product name is the same in every locale.
    label: "Claude Code CLI",
    modelFamilies: ["Claude "],
    acpRegistryAgentIds: ["claude-acp"],
    settingsSchema: ClaudeSettings,
  },
  cursorClient,
  grokClient,
  fxClient,
  openCodeClient,
  {
    driverKind: ProviderDriverKind.make("antigravity"),
    label: "Antigravity",
    modelFamilies: ["Gemini "],
    acpRegistryAgentIds: ["antigravity-acp"],
    settingsSchema: AntigravitySettings,
  },
  kiroClient,
  museClient,
  piClient,
  acpRegistryClient,
]);

export function getProviderClient(driver: string | null | undefined) {
  return isProviderDriverKind(driver) ? providerClients.get(driver) : undefined;
}

export function resolveModelShortName(
  model: { readonly name: string; readonly shortName?: string | undefined },
  driverKind: ProviderDriverKind | null | undefined,
): string | undefined {
  if (model.shortName) return model.shortName;
  const families = driverKind ? providerClients.get(driverKind)?.modelFamilies : undefined;
  return modelShortName(model.name, families ?? []);
}
