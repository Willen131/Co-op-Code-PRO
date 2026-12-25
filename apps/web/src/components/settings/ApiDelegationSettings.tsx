import {
  apiDelegationTargets,
  ExpertProfile,
  MAX_API_DELEGATION_RULE_CHARS,
  MAX_API_DELEGATION_TARGETS,
  type EnvironmentId,
  type ProviderInstanceId,
  type ServerSettings,
  type TextGeneratorConfig,
} from "@coop-code/contracts";
import { Link } from "@tanstack/react-router";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { AsyncResult } from "effect/reactivity";
import { useGT, useMessages } from "gt-react";
import { useState } from "react";
import {
  hasEnabledDelegationTarget,
  useApiDelegationSettingsUpdate,
} from "../../hooks/useApiDelegationSettingsUpdate";
import {
  refreshTextGeneratorModels,
  textGeneratorDisplayName,
  useTextGeneratorModels,
} from "../../textGenerators";
import { Button } from "../ui/button";
import {
  Combobox,
  ComboboxEmpty,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
  ComboboxPopup,
} from "../ui/combobox";
import { Input } from "../ui/input";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { Textarea } from "../ui/textarea";
import { useSettingsScope } from "./SettingsScopeContext";
import { SettingsPageContainer, SettingsRow, SettingsSection } from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

function DelegationModelControl({
  environmentId,
  instanceId,
  config,
  value,
  disabled,
  onChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly instanceId: ProviderInstanceId;
  readonly config: TextGeneratorConfig;
  readonly value: string;
  readonly disabled: boolean;
  readonly onChange: (value: string) => void;
}) {
  const gt = useGT();
  const result = useTextGeneratorModels(environmentId, instanceId, config);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshError, setRefreshError] = useState<string | null>(null);
  const [manual, setManual] = useState(false);
  const models = AsyncResult.isSuccess(result) ? result.value : [];
  const error = refreshError ?? Option.getOrUndefined(AsyncResult.error(result));
  const loading = !error && !AsyncResult.isSuccess(result);
  const selected =
    models.find((model) => model.id === value) ?? (value ? { id: value, name: value } : null);
  const options =
    selected && !models.some((model) => model.id === selected.id) ? [...models, selected] : models;

  async function refresh() {
    setRefreshing(true);
    setRefreshError(null);
    const outcome = await refreshTextGeneratorModels(environmentId, instanceId).finally(() =>
      setRefreshing(false),
    );
    if ("error" in outcome) setRefreshError(outcome.error);
  }

  return (
    <>
      <div className="flex items-center gap-2">
        <div className="min-w-0 flex-1">
          {manual ? (
            <Input
              aria-label={gt("Model ID")}
              value={value}
              maxLength={256}
              disabled={disabled}
              onChange={(event) => onChange(event.target.value)}
            />
          ) : (
            <Combobox
              items={options}
              value={selected}
              disabled={disabled || options.length === 0}
              itemToStringValue={(model) => model.id}
              itemToStringLabel={(model) => model.name}
              isItemEqualToValue={(model, other) => model.id === other.id}
              filter={(model, query) =>
                `${model.name} ${model.id}`
                  .toLocaleLowerCase()
                  .includes(query.trim().toLocaleLowerCase())
              }
              onValueChange={(model) => onChange(model?.id ?? "")}
            >
              <ComboboxInput
                size="sm"
                aria-label={gt("Model ID")}
                placeholder={gt("Choose a model")}
              />
              <ComboboxPopup>
                <ComboboxEmpty>{gt("No matching models")}</ComboboxEmpty>
                <ComboboxList>
                  {(model: (typeof options)[number]) => (
                    <ComboboxItem key={model.id} value={model}>
                      <div className="min-w-0">
                        <div className="truncate">{model.name}</div>
                        {model.name !== model.id && (
                          <div className="truncate text-xs text-muted-foreground">{model.id}</div>
                        )}
                      </div>
                    </ComboboxItem>
                  )}
                </ComboboxList>
              </ComboboxPopup>
            </Combobox>
          )}
        </div>
        <Button
          size="sm-pill"
          variant="outline"
          disabled={disabled || refreshing}
          aria-busy={refreshing}
          aria-label={gt("Refresh models")}
          onClick={() => void refresh()}
        >
          {gt("Refresh")}
        </Button>
      </div>
      {error ? (
        <p role="alert" className="break-all text-xs text-destructive">
          {error}
        </p>
      ) : loading || refreshing ? (
        <p role="status" className="text-xs text-muted-foreground">
          {gt("Loading the model list.")}
        </p>
      ) : models.length === 0 ? (
        <p role="status" className="text-xs text-muted-foreground">
          {gt("The API returned no models.")}
        </p>
      ) : null}
      {manual || error || (!loading && models.length === 0) ? (
        <Button
          size="sm-pill"
          variant="ghost"
          disabled={disabled}
          onClick={() => setManual(!manual)}
        >
          {manual ? gt("Choose from the model list") : gt("Enter model ID manually")}
        </Button>
      ) : null}
    </>
  );
}

const validExpertProfile = Schema.is(ExpertProfile);

function DelegationTargets({
  environmentId,
  profiles,
  defaultName,
  generators,
  disabled,
  onSave,
}: {
  readonly environmentId: EnvironmentId;
  readonly profiles: ReadonlyArray<ExpertProfile>;
  readonly defaultName: string | null;
  readonly generators: ReadonlyArray<readonly [ProviderInstanceId, TextGeneratorConfig]>;
  readonly disabled: boolean;
  readonly onSave: (
    profiles: ReadonlyArray<ExpertProfile>,
    defaultName: string | null,
  ) => Promise<boolean>;
}) {
  const gt = useGT();
  const messages = useMessages();
  const [draft, setDraft] = useState<{
    readonly original: string | null;
    readonly profile: ExpertProfile;
  } | null>(null);
  const current = draft?.profile;
  const selected = generators.find(([id]) => id === current?.instanceId);
  const candidate = current && {
    ...current,
    name: current.name.trim(),
    model: current.model.trim(),
  };
  const valid = Boolean(
    candidate &&
    validExpertProfile(candidate) &&
    selected &&
    (candidate.name.toLowerCase() !== "default" || draft?.original?.toLowerCase() === "default") &&
    !profiles.some(
      (profile) =>
        profile.name !== draft?.original &&
        profile.name.toLowerCase() === candidate.name.toLowerCase(),
    ),
  );
  function update(patch: Partial<ExpertProfile>) {
    if (draft) setDraft({ ...draft, profile: { ...draft.profile, ...patch } });
  }
  async function persistProfile() {
    if (disabled || !valid || !candidate || !draft) return;
    const next =
      draft.original === null
        ? [...profiles, candidate]
        : profiles.map((profile) => (profile.name === draft.original ? candidate : profile));
    const nextDefault =
      (defaultName !== null && draft.original === defaultName) || profiles.length === 0
        ? candidate.name
        : defaultName;
    if (await onSave(next, nextDefault)) setDraft(null);
  }

  return (
    <>
      <SettingsRow
        title={gt("Delegation targets")}
        control={
          <Button
            size="sm-pill"
            variant="outline"
            render={<Link to="/settings/providers" hash="text-generators" />}
          >
            {gt("Text generators")}
          </Button>
        }
      />
      {profiles.map((profile) => (
        <SettingsRow
          key={profile.name}
          title={profile.name}
          description={profile.model}
          control={
            <div className="flex flex-wrap justify-end gap-2">
              <Button
                size="sm-pill"
                variant="outline"
                aria-pressed={defaultName === profile.name}
                disabled={
                  disabled ||
                  (defaultName !== profile.name &&
                    !generators.some(([id]) => id === profile.instanceId))
                }
                onClick={() =>
                  void onSave(profiles, defaultName === profile.name ? null : profile.name)
                }
              >
                {defaultName === profile.name ? gt("Default target") : gt("Set as default")}
              </Button>
              <Button
                size="sm-pill"
                variant="outline"
                disabled={disabled}
                onClick={() => setDraft({ original: profile.name, profile })}
              >
                {gt("Edit")}
              </Button>
              <Button
                size="sm-pill"
                variant="destructive-outline"
                disabled={disabled}
                onClick={() =>
                  void onSave(
                    profiles.filter(({ name }) => name !== profile.name),
                    defaultName === profile.name ? null : defaultName,
                  ).then((saved) => {
                    if (saved && draft?.original === profile.name) setDraft(null);
                  })
                }
              >
                {gt("Remove")}
              </Button>
            </div>
          }
        />
      ))}
      {current && draft ? (
        <div className="mx-3 my-2 divide-y divide-hairline rounded-xl bg-subcard sm:mx-4">
          <SettingsRow
            title={gt("Expert profile name")}
            control={
              <Input
                aria-label={gt("Expert profile name")}
                disabled={disabled}
                value={current.name}
                maxLength={64}
                onChange={(event) => update({ name: event.target.value })}
              />
            }
          />
          <SettingsRow
            title={gt("Model API")}
            control={
              <Select
                value={selected?.[0] ?? null}
                disabled={disabled || !generators.length}
                onValueChange={(value) => {
                  const generator = generators.find(([id]) => id === value);
                  if (generator && generator[0] !== current.instanceId)
                    update({ instanceId: generator[0], model: "" });
                }}
              >
                <SelectTrigger size="sm" aria-label={gt("Model API")}>
                  <SelectValue>
                    {selected
                      ? textGeneratorDisplayName(selected[1], messages)
                      : gt("Choose a model API")}
                  </SelectValue>
                </SelectTrigger>
                <SelectPopup align="end" alignItemWithTrigger={false}>
                  {generators.map(([id, config]) => (
                    <SelectItem key={id} value={id}>
                      {textGeneratorDisplayName(config, messages)}
                    </SelectItem>
                  ))}
                </SelectPopup>
              </Select>
            }
          />
          {selected && (
            <SettingsRow
              title={gt("Model ID")}
              control={
                <div className="grid w-72 max-w-full gap-2">
                  <DelegationModelControl
                    key={selected[0]}
                    environmentId={environmentId}
                    instanceId={selected[0]}
                    config={selected[1]}
                    disabled={disabled}
                    value={current.model}
                    onChange={(model) => update({ model })}
                  />
                </div>
              }
            />
          )}
          <SettingsRow
            title={gt("Review context before sending")}
            control={
              <Switch
                aria-label={gt("Review context before sending")}
                checked={current.reviewBeforeSend ?? false}
                disabled={disabled}
                onCheckedChange={(reviewBeforeSend) => update({ reviewBeforeSend })}
              />
            }
          />
          <SettingsRow
            title={gt("Allow workspace context")}
            description={gt(
              "Referenced files, diffs, images, and selected conversation excerpts can be sent to this model API.",
            )}
            control={
              <Switch
                aria-label={gt("Allow workspace context")}
                checked={current.allowWorkspaceContext ?? false}
                disabled={disabled}
                onCheckedChange={(allowWorkspaceContext) =>
                  update({
                    allowWorkspaceContext,
                    ...(allowWorkspaceContext ? {} : { allowWorkspaceWrites: false }),
                  })
                }
              />
            }
          />
          <SettingsRow
            title={gt("Allow approved workspace edits")}
            description={gt("Every expert edit requires approval in the Code conversation.")}
            control={
              <Switch
                aria-label={gt("Allow approved workspace edits")}
                checked={current.allowWorkspaceWrites ?? false}
                disabled={disabled || !current.allowWorkspaceContext}
                onCheckedChange={(allowWorkspaceWrites) => update({ allowWorkspaceWrites })}
              />
            }
          />
          <div className="flex justify-end gap-2 px-4 py-3">
            <Button
              size="sm-pill"
              variant="outline"
              disabled={disabled}
              onClick={() => setDraft(null)}
            >
              {gt("Cancel")}
            </Button>
            <Button
              size="sm-pill"
              disabled={disabled || !valid}
              onClick={() => void persistProfile()}
            >
              {gt("Save")}
            </Button>
          </div>
        </div>
      ) : (
        <div className="px-4 py-3">
          <Button
            size="sm-pill"
            variant="outline"
            disabled={
              disabled || !generators.length || profiles.length >= MAX_API_DELEGATION_TARGETS
            }
            onClick={() => {
              const first = generators[0];
              if (first)
                setDraft({
                  original: null,
                  profile: { name: "", instanceId: first[0], model: "" },
                });
            }}
          >
            {gt("Add delegation target")}
          </Button>
        </div>
      )}
    </>
  );
}

function DelegationForm({
  environmentId,
  settings,
}: {
  readonly environmentId: EnvironmentId;
  readonly settings: ServerSettings;
}) {
  const gt = useGT();
  const setting = useSearchableSetting();
  const { disabled, toggleDisabled, mobile, persistPatch } =
    useApiDelegationSettingsUpdate(environmentId);
  const [draft, setDraft] = useState<{ enabled?: boolean; rule?: string } | null>(null);
  const { apiDelegation } = settings;
  const current = { ...apiDelegation, ...draft };
  const generators = (
    Object.entries(settings.textGenerators) as Array<[ProviderInstanceId, TextGeneratorConfig]>
  ).filter(([, config]) => config.enabled);
  const { profiles, defaultName } = apiDelegationTargets(apiDelegation);
  const hasTarget = hasEnabledDelegationTarget(settings);

  const guardLabels = {
    redact: gt("Redact suspected credentials (default)"),
    block: gt("Block all credential matches"),
    minimal: gt("Block only sensitive files and configured keys"),
    off: gt("Allow sensitive attachments with approval"),
  };
  async function persist() {
    if (!draft || disabled || (current.enabled && !hasTarget)) return;
    if (
      await persistPatch({ ...draft, ...(draft.rule !== undefined && { rule: draft.rule.trim() }) })
    )
      setDraft(null);
  }

  return (
    <SettingsSection {...setting("api-delegation")}>
      <SettingsRow
        title={gt("On-demand automatic delegation")}
        description={gt(
          "Code sends public research or analysis to the selected model API when your rule matches. It uses the reply to continue the task.",
        )}
        control={
          <Switch
            aria-label={gt("On-demand automatic delegation")}
            checked={current.enabled}
            disabled={toggleDisabled || (!current.enabled && !hasTarget)}
            onCheckedChange={(enabled) =>
              mobile ? void persistPatch({ enabled }) : setDraft({ ...draft, enabled })
            }
          />
        }
      />
      <SettingsRow
        title={gt("When to delegate")}
        description={gt(
          "Leave blank to delegate when the task needs public research or analysis of public text.",
        )}
      >
        <div className="mt-3 space-y-2">
          <Textarea
            aria-label={gt("When to delegate")}
            value={current.rule}
            rows={3}
            maxLength={MAX_API_DELEGATION_RULE_CHARS}
            disabled={disabled}
            onChange={(event) => setDraft({ ...draft, rule: event.target.value })}
          />
          <Button
            size="sm-pill"
            variant="outline"
            disabled={disabled || draft === null || (current.enabled && !hasTarget)}
            onClick={() => void persist()}
          >
            {gt("Save")}
          </Button>
        </div>
      </SettingsRow>
      <SettingsRow
        title={gt("Outbound credential protection")}
        control={
          <Select
            value={apiDelegation.credentialGuardMode}
            disabled={disabled}
            onValueChange={(mode) => {
              if (mode && Object.hasOwn(guardLabels, mode))
                void persistPatch({ credentialGuardMode: mode });
            }}
          >
            <SelectTrigger size="sm" aria-label={gt("Outbound credential protection")}>
              <SelectValue>{guardLabels[apiDelegation.credentialGuardMode]}</SelectValue>
            </SelectTrigger>
            <SelectPopup align="end" alignItemWithTrigger={false}>
              {(["redact", "block", "minimal", "off"] as const).map((mode) => (
                <SelectItem key={mode} value={mode}>
                  {guardLabels[mode]}
                </SelectItem>
              ))}
            </SelectPopup>
          </Select>
        }
      >
        {apiDelegation.credentialGuardMode === "off" && (
          <p
            role="alert"
            className="mt-2 rounded-xl bg-error-surface px-3.5 py-2.5 text-sm text-destructive"
          >
            {gt(
              "Approved attachments can send local .env files or real keys to the external model API. The model cannot request these files or keys on its own.",
            )}
          </p>
        )}
      </SettingsRow>
      <DelegationTargets
        environmentId={environmentId}
        profiles={profiles}
        defaultName={defaultName}
        generators={generators}
        disabled={disabled}
        onSave={(specialists, defaultSpecialist) =>
          persistPatch({ specialists, defaultSpecialist, target: null })
        }
      />
    </SettingsSection>
  );
}

export function ApiDelegationSettingsPage() {
  const gt = useGT();
  const { connectedEnvironments } = useSettingsScope();
  const environment = connectedEnvironments[0];
  const settings = environment?.serverConfig?.settings;
  return (
    <SettingsPageContainer>
      {environment && settings ? (
        <DelegationForm
          key={environment.environmentId}
          environmentId={environment.environmentId}
          settings={settings}
        />
      ) : (
        <p className="rounded-xl bg-subcard px-4 py-3 text-sm text-muted-foreground">
          {gt("Connect an environment to configure API delegation.")}
        </p>
      )}
    </SettingsPageContainer>
  );
}
