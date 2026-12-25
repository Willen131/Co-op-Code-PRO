import {
  type EnvironmentId,
  isSecretReference,
  type ModelSelection,
  type ProviderInstanceId,
  type SecretReference,
  type ServerProvider,
  TextGeneratorConfig,
  type TextGeneratorModel,
} from "@coop-code/contracts";
import { createModelSelection, pickModelSelection } from "@coop-code/shared/model";
import { AsyncResult } from "effect/reactivity";
import * as Option from "effect/Option";
import * as Schema from "effect/Schema";
import { CheckIcon, ChevronRightIcon, MoreVertical, PlusIcon } from "lucide-react";
import { useState } from "react";
import { msg, T, useGT, useMessages, Var } from "gt-react";

import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import {
  checkTextGeneratorConfig,
  rereadTextGeneratorModels,
  nextTextGeneratorId,
  refreshTextGeneratorModels,
  testTextGeneratorModel,
  useTextGenerationTargets,
  useTextGeneratorModels,
  TEXT_GENERATOR_PRESETS,
  type TextGeneratorPreset,
  textGeneratorBrand,
  textGeneratorDisplayName,
  textGeneratorPreset,
} from "../../textGenerators";
import { getTextGenerationModelOptionsByInstance, selectsPlanAgent } from "../../modelSelection";
import { providerInstanceEntriesFor } from "../../providerInstances";
import { ProviderInstanceIcon } from "../chat/ProviderInstanceIcon";
import { ProviderModelPicker } from "../chat/ProviderModelPicker";
import { TraitsPicker } from "../chat/TraitsPicker";
import {
  AlertDialog,
  AlertDialogClose,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogPopup,
  AlertDialogTitle,
} from "../ui/alert-dialog";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { Collapsible, CollapsiblePanel, CollapsibleTrigger } from "../ui/collapsible";
import { RefreshIcon } from "../ui/refresh-icon";
import { toastManager } from "../ui/toast";
import {
  Dialog,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogPanel,
  DialogPopup,
  DialogTitle,
} from "../ui/dialog";
import { Input } from "../ui/input";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Label } from "../ui/label";
import { Spinner } from "../ui/spinner";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { WizardFooter, WizardHeader, WizardPanel, WizardPopup } from "../ui/wizard";
import { SecretSourceInput, useSecretSources } from "./SecretSourceInput";
import { useSearchableSetting } from "./settingsSearch";
import { SETTINGS_PICKER_TRIGGER_CLASSNAME, SettingsRow, SettingsSection } from "./settingsLayout";
import {
  filterReviewGuideProviders,
  findQuickDefaultTextGeneratorCandidate,
  pickAutoDefaultModel,
  type ResolvedTextGenerationAssignmentView,
  resolveTextGenerationAssignments,
} from "./textGeneratorsSettings.logic";

const decodeTextGenerator = Schema.decodeUnknownOption(TextGeneratorConfig);

type Saved = { readonly id: ProviderInstanceId; readonly config: TextGeneratorConfig };
type Editing = Saved | "new";

/** Rows that list, add, edit, and remove one environment's text generators. */
export function TextGeneratorsSettings({
  environmentId,
  environmentLabel,
  providers,
  readOnly,
}: {
  readonly environmentId: EnvironmentId;
  readonly environmentLabel: string;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly readOnly: boolean;
}) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const messages = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const [editing, setEditing] = useState<Editing | null>(null);
  const [removing, setRemoving] = useState<ProviderInstanceId | null>(null);
  const [viewing, setViewing] = useState<Saved | null>(null);
  const generators = Object.entries(settings.textGenerators) as Array<
    [ProviderInstanceId, TextGeneratorConfig]
  >;
  const removingConfig = removing === null ? undefined : settings.textGenerators[removing];
  const quickDefaultCandidate = readOnly
    ? null
    : findQuickDefaultTextGeneratorCandidate(settings, providers);

  return (
    <>
      <SettingsSection
        {...setting("text-generators")}
        headerAction={
          !readOnly ? (
            <Button size="xs" variant="outline" onClick={() => setEditing("new")}>
              <PlusIcon className="size-3" aria-hidden />
              <T>Add generator</T>
            </Button>
          ) : null
        }
      >
        {generators.length === 0 ? (
          <SettingsRow
            title={gt("No text generators yet")}
            description={gt(
              "Add a model API to write thread titles, commit messages, and other short text without starting a coding agent.",
            )}
          />
        ) : null}
        {generators.map(([id, config]) => {
          const name = textGeneratorDisplayName(config, messages);
          return (
            <SettingsRow
              key={id}
              title={
                <span className="inline-flex items-center gap-2.5">
                  <ProviderInstanceIcon
                    driverKind={textGeneratorBrand(config)}
                    displayName={name}
                    badgeContent="none"
                  />
                  {name}
                </span>
              }
              description={
                // Indented past the icon so it lines up with the name.
                <span className="block truncate ps-7.5">
                  {config.enabled ? "" : gt("Off · ")}
                  {config.baseUrl.replace(/^https?:\/\//, "")}
                  {config.defaultModel ? ` · ${config.defaultModel}` : ""}
                </span>
              }
              control={
                readOnly ? null : (
                  <div className="flex items-center gap-2">
                    <Menu>
                      <MenuTrigger
                        render={
                          <Button
                            size="icon-sm"
                            variant="ghost-muted"
                            aria-label={gt("More actions for {name}", { name })}
                          />
                        }
                      >
                        <MoreVertical />
                      </MenuTrigger>
                      <MenuPopup align="end">
                        <MenuItem onClick={() => setEditing({ id, config })}>
                          <T>Edit</T>
                        </MenuItem>
                        <MenuItem
                          disabled={!config.enabled}
                          onClick={() => setViewing({ id, config })}
                        >
                          <T>Show models</T>
                        </MenuItem>
                        <MenuItem variant="destructive" onClick={() => setRemoving(id)}>
                          <T>Remove</T>
                        </MenuItem>
                      </MenuPopup>
                    </Menu>
                    <Switch
                      checked={config.enabled}
                      onCheckedChange={(enabled) =>
                        updateSettings({ textGenerators: { [id]: { ...config, enabled } } })
                      }
                      aria-label={gt("Enable {name}", { name })}
                    />
                  </div>
                )
              }
            />
          );
        })}
        {quickDefaultCandidate !== null ? (
          <SettingsRow
            title={gt("Use {name} as your default text generation model", {
              name: textGeneratorDisplayName(quickDefaultCandidate.config, messages),
            })}
            description={gt(
              "Switch thread titles and general short text generation to {model} with one click.",
              { model: quickDefaultCandidate.model },
            )}
            control={
              <Button
                size="xs"
                variant="default"
                onClick={() =>
                  updateSettings({
                    textGenerationModelSelection: createModelSelection(
                      quickDefaultCandidate.id,
                      quickDefaultCandidate.model,
                    ),
                  })
                }
              >
                <T>Set as default text generation model</T>
              </Button>
            }
          />
        ) : null}
      </SettingsSection>
      <TextGenerationAssignmentsSection
        environmentId={environmentId}
        providers={providers}
        readOnly={readOnly}
      />
      {editing !== null ? (
        <TextGeneratorWizard
          environmentId={environmentId}
          editing={editing}
          providers={providers}
          onClose={() => setEditing(null)}
          onSave={(id, config) =>
            updateSettings(
              { textGenerators: { [id]: config } },
              { onSaved: () => rereadTextGeneratorModels(environmentId, id) },
            )
          }
          newId={(preset) => nextTextGeneratorId(preset.id, settings, providers)}
        />
      ) : null}
      {viewing !== null ? (
        <TextGeneratorModelsDialog
          environmentId={environmentId}
          saved={viewing}
          onClose={() => setViewing(null)}
        />
      ) : null}
      <AlertDialog
        open={removingConfig !== undefined}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
      >
        <AlertDialogPopup>
          <AlertDialogHeader>
            <AlertDialogTitle>
              <T>
                Remove{" "}
                <Var>
                  {removingConfig ? textGeneratorDisplayName(removingConfig, messages) : ""}
                </Var>
                ?
              </T>
            </AlertDialogTitle>
            <AlertDialogDescription>
              <T>
                This deletes the API key stored on <Var>{environmentLabel}</Var>. Anything set to
                use this generator falls back to the text generation model.
              </T>
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogClose render={<Button variant="outline" />}>
              <T>Cancel</T>
            </AlertDialogClose>
            <Button
              variant="destructive"
              onClick={() => {
                if (removing !== null) updateSettings({ textGenerators: { [removing]: null } });
                setRemoving(null);
              }}
            >
              <T>Remove</T>
            </Button>
          </AlertDialogFooter>
        </AlertDialogPopup>
      </AlertDialog>
    </>
  );
}

/** Text tasks a generator can write, in the order the settings pages show them. */
const TASKS = [
  { key: "textGenerationModelSelection", label: msg("Thread titles and other generated text") },
  {
    key: "sourceControlWriterModelSelection",
    label: msg("Commit messages, pull requests, and branch names"),
  },
  { key: "speechPostProcessingModelSelection", label: msg("Voice transcript cleanup") },
] as const;

function TextGeneratorWizard({
  environmentId,
  editing,
  providers,
  onClose,
  onSave,
  newId,
}: {
  readonly environmentId: EnvironmentId;
  readonly editing: Editing;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly onClose: () => void;
  readonly onSave: (id: ProviderInstanceId, config: TextGeneratorConfig) => void;
  readonly newId: (preset: TextGeneratorPreset) => ProviderInstanceId;
}) {
  const messages = useMessages();
  const gt = useGT();
  const existing = editing === "new" ? null : editing.config;
  const [preset, setPreset] = useState(TEXT_GENERATOR_PRESETS[0]!);
  const [baseUrl, setBaseUrl] = useState(existing?.baseUrl ?? preset.baseUrl);
  const [label, setLabel] = useState(existing?.label ?? "");
  const [defaultModel, setDefaultModel] = useState(existing?.defaultModel ?? "");
  const [fetchedModels, setFetchedModels] = useState<ReadonlyArray<TextGeneratorModel> | null>(
    null,
  );
  const [fetchingModels, setFetchingModels] = useState(false);
  const secretSources = useSecretSources(environmentId);
  const [keyDraft, setKeyDraft] = useState<string | SecretReference>(
    isSecretReference(existing?.apiKey) ? existing.apiKey : "",
  );
  const [keyValid, setKeyValid] = useState(true);
  const [checking, setChecking] = useState(false);
  const [checkError, setCheckError] = useState<string | null>(null);
  const [modelCount, setModelCount] = useState<number | null>(null);
  // Fixed once saved, so editing the form again after Back updates the same generator.
  const [savedId, setSavedId] = useState<ProviderInstanceId | null>(
    editing === "new" ? null : editing.id,
  );

  // A saved literal key arrives redacted; sending the marker back keeps it.
  const storedKey = typeof existing?.apiKey === "string" ? existing.apiKey : "";
  const apiKey = typeof keyDraft === "string" ? keyDraft.trim() || storedKey : keyDraft;
  const kind = existing?.kind ?? preset.kind;
  const trimmedDefaultModel = defaultModel.trim();
  const config = decodeTextGenerator({
    kind,
    ...(label.trim() ? { label: label.trim() } : {}),
    baseUrl: baseUrl.trim(),
    ...(trimmedDefaultModel ? { defaultModel: trimmedDefaultModel } : {}),
    apiKey,
    enabled: existing?.enabled ?? true,
  });
  const keyRequired = existing === null && preset.id !== "custom";
  const baseUrlEditable =
    existing === null ? preset.id === "custom" : !textGeneratorPreset(existing);
  const canConnect = keyValid && Option.isSome(config) && (!keyRequired || apiKey !== "");
  const name = Option.isSome(config)
    ? textGeneratorDisplayName(config.value, messages)
    : messages(preset.label);

  const fetchModels = async () => {
    if (!canConnect || fetchingModels || checking) return;
    const id = savedId ?? newId(preset);
    setFetchingModels(true);
    setCheckError(null);
    const result = await checkTextGeneratorConfig(environmentId, id, config.value);
    setFetchingModels(false);
    if ("error" in result) {
      setCheckError(result.error);
      return;
    }
    setFetchedModels(result.models);
    setDefaultModel((current) => pickAutoDefaultModel(current, result.models));
  };

  const connect = async () => {
    if (!canConnect || checking || fetchingModels) return;
    const id = savedId ?? newId(preset);
    setChecking(true);
    setCheckError(null);
    // The form is disabled while this runs, so the checked config is the one saved below.
    const result = await checkTextGeneratorConfig(environmentId, id, config.value);
    setChecking(false);
    if ("error" in result) {
      setCheckError(result.error);
      return;
    }
    const nextDefaultModel = pickAutoDefaultModel(defaultModel, result.models);
    setFetchedModels(result.models);
    setDefaultModel(nextDefaultModel);
    onSave(
      id,
      nextDefaultModel ? { ...config.value, defaultModel: nextDefaultModel } : config.value,
    );
    setSavedId(id);
    setModelCount(result.models.length);
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <WizardPopup>
        <WizardHeader
          title={
            existing
              ? gt("Edit {name}", { name: textGeneratorDisplayName(existing, messages) })
              : gt("Add a text generator")
          }
          description={gt(
            "Writes thread titles, commit messages, and other short text without starting a coding agent. Your API key is stored on this environment.",
          )}
        />
        <WizardPanel>
          {modelCount === null ? (
            <form
              className="grid gap-4"
              onSubmit={(event) => {
                event.preventDefault();
                void connect();
              }}
            >
              <fieldset disabled={checking} className="contents">
                {existing === null ? (
                  <div className="grid gap-1.5">
                    <span className="text-sm font-medium">
                      <T>Service</T>
                    </span>
                    <Select
                      value={preset.id}
                      disabled={checking}
                      onValueChange={(id) => {
                        const candidate = TEXT_GENERATOR_PRESETS.find((option) => option.id === id);
                        if (!candidate || candidate.id === preset.id) return;
                        setPreset(candidate);
                        setBaseUrl(candidate.baseUrl);
                        setKeyDraft("");
                        setDefaultModel("");
                        setFetchedModels(null);
                        setCheckError(null);
                      }}
                    >
                      <SelectTrigger aria-label={gt("Service")}>
                        <SelectValue>
                          {preset.id === "custom" ? gt("Custom") : messages(preset.label)}
                        </SelectValue>
                      </SelectTrigger>
                      <SelectPopup align="start" alignItemWithTrigger={false}>
                        {TEXT_GENERATOR_PRESETS.map((candidate) => (
                          <SelectItem key={candidate.id} value={candidate.id}>
                            {candidate.id === "custom" ? gt("Custom") : messages(candidate.label)}
                          </SelectItem>
                        ))}
                      </SelectPopup>
                    </Select>
                  </div>
                ) : null}
                <div className="grid gap-1.5">
                  <Label htmlFor="text-generator-url">
                    <T>Base URL</T>
                  </Label>
                  <Input
                    id="text-generator-url"
                    placeholder="http://localhost:11434/v1"
                    value={baseUrl}
                    readOnly={!baseUrlEditable}
                    onChange={(event) => {
                      setBaseUrl(event.target.value);
                      setCheckError(null);
                    }}
                    spellCheck={false}
                    autoFocus={existing === null && preset.id === "custom"}
                  />
                </div>
                <div className="grid gap-1.5">
                  <Label htmlFor="text-generator-key">
                    {keyRequired ? gt("API key") : gt("API key (optional)")}
                  </Label>
                  <SecretSourceInput
                    id="text-generator-key"
                    aria-label={gt("API key")}
                    value={keyDraft}
                    configured={storedKey !== ""}
                    sources={secretSources}
                    onChange={(event) => {
                      setKeyDraft(event.target.value);
                      setCheckError(null);
                    }}
                    onSecretChange={(secret) => setKeyDraft(secret ?? "")}
                    autoFocus={existing === null && preset.id !== "custom"}
                    onValidityChange={setKeyValid}
                  />
                </div>
                <div className="grid gap-1.5">
                  <Label htmlFor="text-generator-label">
                    <T>Name (optional)</T>
                  </Label>
                  <Input
                    id="text-generator-label"
                    placeholder={
                      existing !== null
                        ? textGeneratorDisplayName(existing, messages)
                        : preset.id === "custom"
                          ? gt("e.g. My local model")
                          : messages(preset.label)
                    }
                    value={label}
                    onChange={(event) => setLabel(event.target.value)}
                  />
                </div>
                <div className="grid gap-1.5">
                  <Label htmlFor="text-generator-default-model">
                    <T>Default model (optional)</T>
                  </Label>
                  <div className="flex items-center gap-2">
                    <div className="min-w-0 flex-1">
                      <Input
                        id="text-generator-default-model"
                        placeholder={fetchedModels?.[0]?.id ?? gt("e.g. deepseek-chat")}
                        value={defaultModel}
                        onChange={(event) => setDefaultModel(event.target.value)}
                        spellCheck={false}
                      />
                    </div>
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={!canConnect || fetchingModels || checking}
                      onClick={() => void fetchModels()}
                    >
                      {fetchingModels ? <Spinner /> : null}
                      <T>Fetch models</T>
                    </Button>
                  </div>
                  <p className="text-xs text-muted-foreground">
                    <T>
                      Used automatically as a fallback when no coding agent is bound for short text
                      generation.
                    </T>
                  </p>
                  {fetchedModels !== null && fetchedModels.length > 0 ? (
                    <TextGeneratorModelList
                      models={fetchedModels}
                      selected={trimmedDefaultModel || null}
                      onSelect={(modelId) => setDefaultModel(modelId)}
                    />
                  ) : null}
                </div>
                {checkError ? (
                  <p role="alert" className="text-sm text-destructive">
                    {checkError}
                  </p>
                ) : null}
              </fieldset>
            </form>
          ) : (
            <div className="grid gap-4">
              <p role="status" className="text-sm text-muted-foreground">
                {gt(
                  "{count, plural, one {{name} is connected and lists {count} model.} other {{name} is connected and lists {count} models.}}",
                  { name, count: modelCount },
                )}
              </p>
              <Collapsible>
                <CollapsibleTrigger className="group flex min-h-8 items-center gap-1.5 rounded-md text-start text-sm font-medium text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring">
                  <ChevronRightIcon
                    aria-hidden
                    className="size-4 shrink-0 group-data-panel-open:rotate-90 rtl:rotate-180"
                  />
                  <T>Text generation models (optional)</T>
                </CollapsibleTrigger>
                <CollapsiblePanel animate={false}>
                  <div className="grid grid-cols-[minmax(0,1fr)_auto_auto] items-center gap-x-2 gap-y-4 pt-3">
                    {TASKS.map((task) => (
                      <TextGenerationTaskPicker
                        key={task.key}
                        environmentId={environmentId}
                        providers={providers}
                        settingKey={task.key}
                        label={messages(task.label)}
                      />
                    ))}
                  </div>
                </CollapsiblePanel>
              </Collapsible>
            </div>
          )}
        </WizardPanel>
        <WizardFooter
          leading={
            modelCount !== null ? (
              <Button variant="ghost" onClick={() => setModelCount(null)}>
                <T>Back</T>
              </Button>
            ) : null
          }
        >
          {modelCount === null ? (
            <>
              <Button variant="outline" onClick={onClose}>
                <T>Cancel</T>
              </Button>
              <Button onClick={() => void connect()} disabled={!canConnect || checking}>
                {checking ? <Spinner /> : null}
                {checking ? gt("Connecting") : existing ? gt("Save and continue") : gt("Connect")}
              </Button>
            </>
          ) : (
            <Button autoFocus onClick={onClose}>
              <T>Done</T>
            </Button>
          )}
        </WizardFooter>
      </WizardPopup>
    </Dialog>
  );
}

/** One text task's model, saved as it changes, with every text generation target to pick from. */
function TextGenerationTaskPicker({
  environmentId,
  providers,
  settingKey,
  label,
}: {
  readonly environmentId: EnvironmentId;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly settingKey: (typeof TASKS)[number]["key"];
  readonly label: string;
}) {
  const settings = useEnvironmentSettings(environmentId);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const own = settings[settingKey];
  // Source control and voice follow the text generation model until they get their own.
  const selection = own ?? settings.textGenerationModelSelection;
  const targets = useTextGenerationTargets({
    environmentId,
    settings,
    providers: providers.filter((provider) => provider.supportsTextGeneration !== false),
    projectId: null,
    selections: [selection],
  });
  // Only a text generator's model can be tried cheaply; agents start a whole session.
  const testable = Object.hasOwn(settings.textGenerators, selection.instanceId);
  const testKey = `${selection.instanceId}:${selection.model}`;
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<{
    readonly key: string;
    readonly error: string | null;
  } | null>(null);
  const shown = result?.key === testKey ? result : null;
  const test = async () => {
    setTesting(true);
    const error = await testTextGeneratorModel(
      environmentId,
      selection.instanceId,
      selection.model,
    );
    setTesting(false);
    setResult({ key: testKey, error });
  };
  return (
    <>
      <div className="grid min-w-0 gap-0.5 pe-2">
        <span className="text-sm">{label}</span>
        {shown?.error ? (
          <span role="alert" className="text-xs text-destructive">
            {shown.error}
          </span>
        ) : shown ? (
          <span role="status" className="text-xs text-muted-foreground">
            <T>
              <Var>{selection.model}</Var> answered. It works.
            </T>
          </span>
        ) : own === null ? (
          <span className="text-xs text-muted-foreground">
            <T>Follows the text generation model</T>
          </span>
        ) : null}
      </div>
      <div className="justify-self-end">
        <ProviderModelPicker
          environmentId={environmentId}
          activeInstanceId={selection.instanceId}
          model={selection.model}
          lockedProvider={null}
          instanceEntries={targets.entries}
          modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
            settings,
            targets.providers,
            selection.instanceId,
            selection.model,
          )}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          onInstanceModelChange={(instanceId, model) =>
            updateSettings({ [settingKey]: pickModelSelection(selection, instanceId, model) })
          }
        />
      </div>
      <div className="justify-self-end">
        {testable ? (
          <Button
            size="xs"
            variant="outline"
            aria-busy={testing}
            disabled={testing}
            onClick={() => void test()}
          >
            {/* Keeps the label's width while testing, so the row never reflows. */}
            <span className="relative">
              <span className={testing ? "invisible" : undefined}>
                <T>Test</T>
              </span>
              {testing ? (
                <span className="absolute inset-0 flex items-center justify-center">
                  <Spinner />
                </span>
              ) : null}
            </span>
          </Button>
        ) : null}
      </div>
    </>
  );
}

/** Searchable models; selectable when `onSelect` is given. */
function TextGeneratorModelList({
  models,
  selected,
  onSelect,
}: {
  readonly models: ReadonlyArray<TextGeneratorModel>;
  readonly selected?: string | null;
  readonly onSelect?: (id: string) => void;
}) {
  const gt = useGT();
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const shown = needle
    ? models.filter(
        (model) =>
          model.id.toLowerCase().includes(needle) || model.name.toLowerCase().includes(needle),
      )
    : models;
  return (
    <div className="grid gap-2">
      {models.length > 8 ? (
        <Input
          type="search"
          placeholder={gt("Search models")}
          aria-label={gt("Search models")}
          autoFocus
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      ) : null}
      <div className="max-h-80 overflow-y-auto rounded-lg border divide-y divide-hairline">
        {shown.length === 0 ? (
          <p className="px-3 py-2 text-sm text-muted-foreground">
            <T>No models match.</T>
          </p>
        ) : (
          <ul role={onSelect ? "listbox" : "list"} aria-label={gt("Models")}>
            {shown.map((model) => {
              const isSelected = model.id === selected;
              const label = (
                <>
                  <span className="grid min-w-0 flex-1">
                    <span className="truncate">{model.name}</span>
                    {model.name !== model.id ? (
                      <span className="truncate font-mono text-xs text-muted-foreground">
                        {model.id}
                      </span>
                    ) : null}
                  </span>
                  {isSelected ? <CheckIcon className="size-4 shrink-0 text-primary" /> : null}
                </>
              );
              return (
                <li
                  key={model.id}
                  role={onSelect ? "option" : undefined}
                  aria-selected={onSelect ? isSelected : undefined}
                >
                  {onSelect ? (
                    <button
                      type="button"
                      className="flex w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none"
                      onClick={() => onSelect(model.id)}
                    >
                      {label}
                    </button>
                  ) : (
                    <div className="flex items-center gap-2 px-3 py-2 text-sm">{label}</div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </div>
  );
}

/** A saved generator's models, with a refresh that asks the API again. */
function TextGeneratorModelsDialog({
  environmentId,
  saved,
  onClose,
}: {
  readonly environmentId: EnvironmentId;
  readonly saved: Saved;
  readonly onClose: () => void;
}) {
  const gt = useGT();
  const messages = useMessages();
  const name = textGeneratorDisplayName(saved.config, messages);
  const result = useTextGeneratorModels(environmentId, saved.id, saved.config);
  const [refreshing, setRefreshing] = useState(false);
  const refresh = async () => {
    setRefreshing(true);
    const outcome = await refreshTextGeneratorModels(environmentId, saved.id);
    setRefreshing(false);
    if ("error" in outcome) {
      toastManager.add({
        type: "error",
        title: gt("Couldn't load {name} models", { name }),
        description: outcome.error,
      });
    }
  };
  const models = AsyncResult.isSuccess(result) ? result.value : null;
  const error = Option.getOrUndefined(AsyncResult.error(result));
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogPopup className="max-w-md">
        <DialogHeader>
          <DialogTitle>{gt("{name} models", { name })}</DialogTitle>
          <DialogDescription>
            {models === null
              ? error
                ? gt("The model list couldn't load.")
                : gt("Loading the model list.")
              : gt(
                  "{count, plural, one {{count} model available. Pick one in a text generation model picker.} other {{count} models available. Pick one in a text generation model picker.}}",
                  { count: models.length },
                )}
          </DialogDescription>
        </DialogHeader>
        <DialogPanel>
          {error ? (
            <p role="alert" className="text-sm text-destructive">
              {error}
            </p>
          ) : models === null ? (
            <Spinner tone="muted" />
          ) : (
            <TextGeneratorModelList models={models} />
          )}
        </DialogPanel>
        <DialogFooter variant="bare">
          <Button
            variant="outline"
            aria-busy={refreshing}
            disabled={refreshing}
            onClick={() => void refresh()}
          >
            <RefreshIcon refreshing={refreshing} />
            <T>Refresh</T>
          </Button>
          <Button onClick={onClose}>
            <T>Done</T>
          </Button>
        </DialogFooter>
      </DialogPopup>
    </Dialog>
  );
}

function AssignmentStatusLine({
  assignment,
}: {
  readonly assignment: ResolvedTextGenerationAssignmentView;
}) {
  if (assignment.isFallback) {
    return (
      <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
        <Badge variant="warning" size="sm">
          {assignment.effectiveTarget ? (
            <T>
              Falls back to: <Var>{assignment.effectiveTarget.providerLabel}</Var> /{" "}
              <Var>{assignment.effectiveTarget.modelLabel}</Var>
            </T>
          ) : (
            <T>No usable model available</T>
          )}
        </Badge>
      </div>
    );
  }
  if (!assignment.effectiveTarget) return null;
  return (
    <span className="mt-1 block text-xs text-muted-foreground">
      {assignment.followsDefault ? (
        <T>
          Follows default · Active: <Var>{assignment.effectiveTarget.providerLabel}</Var> /{" "}
          <Var>{assignment.effectiveTarget.modelLabel}</Var>
        </T>
      ) : (
        <T>
          Active: <Var>{assignment.effectiveTarget.providerLabel}</Var> /{" "}
          <Var>{assignment.effectiveTarget.modelLabel}</Var>
        </T>
      )}
    </span>
  );
}

function AssignmentModelControls({
  environmentId,
  selection,
  isTextGenerator,
  instanceEntries,
  modelOptionsByInstance,
  triggerAriaLabel,
  onSelectionChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly selection: ModelSelection;
  readonly isTextGenerator: boolean;
  readonly instanceEntries: ReturnType<typeof providerInstanceEntriesFor>;
  readonly modelOptionsByInstance: ReturnType<typeof getTextGenerationModelOptionsByInstance>;
  readonly triggerAriaLabel: string;
  readonly onSelectionChange: (selection: ModelSelection) => void;
}) {
  const activeEntry = instanceEntries.find((entry) => entry.instanceId === selection.instanceId);
  return (
    <>
      <ProviderModelPicker
        environmentId={environmentId}
        activeInstanceId={selection.instanceId}
        model={selection.model}
        lockedProvider={null}
        instanceEntries={instanceEntries}
        modelOptionsByInstance={modelOptionsByInstance}
        triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
        triggerAriaLabel={triggerAriaLabel}
        onInstanceModelChange={(instanceId, model) =>
          onSelectionChange(pickModelSelection(selection, instanceId, model))
        }
      />
      {!isTextGenerator && activeEntry ? (
        <TraitsPicker
          provider={activeEntry.driverKind}
          models={activeEntry.models}
          model={selection.model}
          modelOptions={selection.options ?? []}
          allowPromptInjectedEffort={false}
          includePlanAgent={selectsPlanAgent(selection.options)}
          triggerClassName={SETTINGS_PICKER_TRIGGER_CLASSNAME}
          onModelOptionsChange={(options) =>
            onSelectionChange(createModelSelection(selection.instanceId, selection.model, options))
          }
        />
      ) : null}
    </>
  );
}

function OptionalAssignmentRow({
  environmentId,
  settingKey,
  title,
  description,
  assignment,
  dedicated,
  selection,
  isTextGenerator,
  canEnable,
  readOnly,
  instanceEntries,
  modelOptionsByInstance,
  triggerAriaLabel,
  switchAriaLabel,
  onToggle,
  onSelectionChange,
}: {
  readonly environmentId: EnvironmentId;
  readonly settingKey:
    | "sourceControlWriterModelSelection"
    | "reviewGuideModelSelection"
    | "speechPostProcessingModelSelection";
  readonly title: string;
  readonly description: string;
  readonly assignment: ResolvedTextGenerationAssignmentView;
  readonly dedicated: boolean;
  readonly selection: ModelSelection | null;
  readonly isTextGenerator: boolean;
  readonly canEnable: boolean;
  readonly readOnly: boolean;
  readonly instanceEntries: ReturnType<typeof providerInstanceEntriesFor>;
  readonly modelOptionsByInstance: ReturnType<typeof getTextGenerationModelOptionsByInstance>;
  readonly triggerAriaLabel: string;
  readonly switchAriaLabel: string;
  readonly onToggle: (checked: boolean) => void;
  readonly onSelectionChange: (selection: ModelSelection) => void;
}) {
  return (
    <SettingsRow
      serverScoped
      settingKeys={[settingKey]}
      title={title}
      description={
        <>
          <span>{description}</span>
          <AssignmentStatusLine assignment={assignment} />
        </>
      }
      control={
        readOnly ? null : (
          <div className="flex flex-wrap items-center justify-end gap-2">
            {dedicated && selection ? (
              <AssignmentModelControls
                environmentId={environmentId}
                selection={selection}
                isTextGenerator={isTextGenerator}
                instanceEntries={instanceEntries}
                modelOptionsByInstance={modelOptionsByInstance}
                triggerAriaLabel={triggerAriaLabel}
                onSelectionChange={onSelectionChange}
              />
            ) : null}
            <Switch
              checked={dedicated}
              disabled={!dedicated && !canEnable}
              onCheckedChange={onToggle}
              aria-label={switchAriaLabel}
            />
          </div>
        )
      }
    />
  );
}

function TextGenerationAssignmentsSection({
  environmentId,
  providers,
  readOnly,
}: {
  readonly environmentId: EnvironmentId;
  readonly providers: ReadonlyArray<ServerProvider>;
  readonly readOnly: boolean;
}) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const messages = useMessages();
  const settings = useEnvironmentSettings(environmentId);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);

  const writerTargets = useTextGenerationTargets({
    environmentId,
    settings,
    providers: providers.filter((provider) => provider.supportsTextGeneration !== false),
    projectId: null,
    selections: [
      settings.textGenerationModelSelection,
      settings.sourceControlWriterModelSelection,
      settings.speechPostProcessingModelSelection,
    ],
  });
  const reviewGuideProviders = filterReviewGuideProviders(settings, providers);
  const reviewGuideEntries = providerInstanceEntriesFor(reviewGuideProviders, settings, null);
  const allAssignmentProviders = [
    ...providers.filter((provider) => !Object.hasOwn(settings.textGenerators, provider.instanceId)),
    ...writerTargets.providers.filter((provider) =>
      Object.hasOwn(settings.textGenerators, provider.instanceId),
    ),
  ];
  const assignments = resolveTextGenerationAssignments({
    settings,
    providers: allAssignmentProviders,
    textGeneratorName: (config) => textGeneratorDisplayName(config, messages),
  });

  const defaultSelection = assignments.default.effective ?? settings.textGenerationModelSelection;
  const sourceControlSelection = settings.sourceControlWriterModelSelection;
  const reviewGuideSelection = settings.reviewGuideModelSelection;
  const speechSelection = settings.speechPostProcessingModelSelection;
  const hasAnyWriterTarget = writerTargets.entries.some(
    (entry) => entry.enabled && entry.isAvailable,
  );
  const hasReviewGuideAgent = assignments.reviewGuide.effective !== null;
  const isGeneratorId = (instanceId: ProviderInstanceId) =>
    Object.hasOwn(settings.textGenerators, instanceId);

  return (
    <SettingsSection {...setting("text-generation-assignments")}>
      <SettingsRow
        serverScoped
        settingKeys={["textGenerationModelSelection"]}
        title={gt("Default text generation model")}
        description={
          <>
            <span>{gt("Used for thread titles and general short text generation.")}</span>
            <AssignmentStatusLine assignment={assignments.default} />
          </>
        }
        control={
          readOnly ? null : !hasAnyWriterTarget ? (
            <span className="text-sm text-muted-foreground">
              <T>No text generation providers available.</T>
            </span>
          ) : (
            <div className="flex flex-wrap items-center justify-end gap-2">
              <AssignmentModelControls
                environmentId={environmentId}
                selection={defaultSelection}
                isTextGenerator={isGeneratorId(defaultSelection.instanceId)}
                instanceEntries={writerTargets.entries}
                modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
                  settings,
                  writerTargets.providers,
                  defaultSelection.instanceId,
                  defaultSelection.model,
                )}
                triggerAriaLabel={gt("Default text generation model")}
                onSelectionChange={(next) => updateSettings({ textGenerationModelSelection: next })}
              />
            </div>
          )
        }
      />

      <OptionalAssignmentRow
        environmentId={environmentId}
        settingKey="sourceControlWriterModelSelection"
        title={gt("Commit and PR writing model")}
        description={gt(
          "Used for commit messages, pull request titles and descriptions, and branch names. Follows the default model when off.",
        )}
        assignment={assignments.sourceControl}
        dedicated={sourceControlSelection !== null}
        selection={sourceControlSelection}
        isTextGenerator={
          sourceControlSelection !== null && isGeneratorId(sourceControlSelection.instanceId)
        }
        canEnable={hasAnyWriterTarget}
        readOnly={readOnly}
        instanceEntries={writerTargets.entries}
        modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
          settings,
          writerTargets.providers,
          sourceControlSelection?.instanceId ?? null,
          sourceControlSelection?.model ?? null,
        )}
        triggerAriaLabel={gt("Commit and PR writing model")}
        switchAriaLabel={gt("Use a separate commit and PR writing model")}
        onToggle={(checked) =>
          updateSettings({
            sourceControlWriterModelSelection: checked
              ? createModelSelection(
                  defaultSelection.instanceId,
                  defaultSelection.model,
                  defaultSelection.options,
                )
              : null,
          })
        }
        onSelectionChange={(next) => updateSettings({ sourceControlWriterModelSelection: next })}
      />

      <OptionalAssignmentRow
        environmentId={environmentId}
        settingKey="reviewGuideModelSelection"
        title={gt("Review guide model")}
        description={gt(
          "Coding agents only (Codex or Claude). Investigates the repository to write pull request guides. Follows the writer or default model when off.",
        )}
        assignment={assignments.reviewGuide}
        dedicated={reviewGuideSelection !== null}
        selection={reviewGuideSelection}
        isTextGenerator={false}
        canEnable={hasReviewGuideAgent}
        readOnly={readOnly}
        instanceEntries={reviewGuideEntries}
        modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
          settings,
          reviewGuideProviders,
          reviewGuideSelection?.instanceId ?? null,
          reviewGuideSelection?.model ?? null,
        )}
        triggerAriaLabel={gt("Review guide model")}
        switchAriaLabel={gt("Use a separate review guide model")}
        onToggle={(checked) => {
          const seed = assignments.reviewGuide.effective;
          updateSettings({
            reviewGuideModelSelection:
              checked && seed
                ? createModelSelection(seed.instanceId, seed.model, seed.options)
                : null,
          });
        }}
        onSelectionChange={(next) => updateSettings({ reviewGuideModelSelection: next })}
      />

      <OptionalAssignmentRow
        environmentId={environmentId}
        settingKey="speechPostProcessingModelSelection"
        title={gt("Voice transcript cleanup model")}
        description={gt(
          "Cleans up dictated text before inserting it. Follows the default model when off.",
        )}
        assignment={assignments.speechPostProcessing}
        dedicated={speechSelection !== null}
        selection={speechSelection}
        isTextGenerator={speechSelection !== null && isGeneratorId(speechSelection.instanceId)}
        canEnable={hasAnyWriterTarget}
        readOnly={readOnly}
        instanceEntries={writerTargets.entries}
        modelOptionsByInstance={getTextGenerationModelOptionsByInstance(
          settings,
          writerTargets.providers,
          speechSelection?.instanceId ?? null,
          speechSelection?.model ?? null,
        )}
        triggerAriaLabel={gt("Voice transcript cleanup model")}
        switchAriaLabel={gt("Use a separate voice transcript cleanup model")}
        onToggle={(checked) =>
          updateSettings({
            speechPostProcessingModelSelection: checked
              ? createModelSelection(
                  defaultSelection.instanceId,
                  defaultSelection.model,
                  defaultSelection.options,
                )
              : null,
          })
        }
        onSelectionChange={(next) => updateSettings({ speechPostProcessingModelSelection: next })}
      />
    </SettingsSection>
  );
}
