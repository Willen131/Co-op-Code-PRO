import {
  isAtomCommandInterrupted,
  squashAtomCommandFailure,
} from "@coop-code/client-runtime/state/runtime";
import {
  AuthSettingsWriteScope,
  DEFAULT_MEMORY_MAX_BYTES,
  GLOBAL_MEMORY_FILENAME,
  isMemoryScopeEnabled,
  type EnvironmentId,
  type MemoryScope,
} from "@coop-code/contracts";
import { useAtomValue } from "@effect/atom-react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  DownloadIcon,
  GlobeIcon,
  PlusIcon,
  ScissorsIcon,
  Trash2Icon,
} from "lucide-react";
import { useState } from "react";
import { T, useGT } from "gt-react";

import { requestConfirmDialog } from "../../confirmDialog";
import { useEnvironmentSettings, useUpdateEnvironmentSettings } from "../../hooks/useSettings";
import { useProjects } from "../../state/entities";
import {
  projectMemoriesEnvironment,
  usePromoteProjectMemoryToGlobal,
  useProjectMemory,
  useSaveProjectMemory,
} from "../../state/projectMemories";
import { useEnvironmentScope } from "../../state/session";
import { Badge } from "../ui/badge";
import { Button } from "../ui/button";
import { isImeComposingKeyEvent } from "../ui/ime-enter-guard";
import { Input } from "../ui/input";
import { Label } from "../ui/label";
import { Select, SelectItem, SelectPopup, SelectTrigger, SelectValue } from "../ui/select";
import { Switch } from "../ui/switch";
import { Textarea } from "../ui/textarea";
import { toastManager } from "../ui/toast";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import {
  appendCard,
  buildMemoryExportFilename,
  buildMemoryScopeEnabledPatch,
  cardsToMarkdown,
  computeProjectMemoryBudget,
  formatMemoryCapacityKb,
  GLOBAL_MEMORY_SELECT_VALUE,
  isLargeMemoryCapacityTier,
  isPresetMemoryCapacity,
  markdownToCards,
  MEMORY_CAPACITY_PRESETS,
  moveCard,
  parseCustomMemoryCapacityKb,
  removeCard,
  resolveSelectedMemoryScope,
  trimMemoryToMaxBytes,
  updateCard,
  type ProjectMemoryCard,
  type ProjectMemoryEditorMode,
} from "./ProjectMemoriesSettingsPanel.logic";
import { useSettingsScope } from "./SettingsScopeContext";
import {
  SettingResetButton,
  SettingsPageContainer,
  SettingsRow,
  SettingsSection,
} from "./settingsLayout";
import { useSearchableSetting } from "./settingsSearch";

function downloadMarkdownFile(filename: string, content: string) {
  const blob = new Blob([content], { type: "text/markdown;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  URL.revokeObjectURL(url);
}

export function ProjectMemoriesSettingsPanel() {
  const setting = useSearchableSetting();
  const { environment } = useSettingsScope();
  const connected =
    environment?.connection.phase === "connected" && environment.serverConfig !== null;

  return (
    <SettingsPageContainer>
      {connected ? (
        <EnvironmentMemoriesContent
          key={environment.environmentId}
          environmentId={environment.environmentId}
        />
      ) : (
        <SettingsSection {...setting("project-memories")}>
          <p className="px-4 py-3 text-sm text-muted-foreground">
            <T>Connect an environment to view and edit global or project memories.</T>
          </p>
        </SettingsSection>
      )}
    </SettingsPageContainer>
  );
}

function EnvironmentMemoriesContent({ environmentId }: { readonly environmentId: EnvironmentId }) {
  const setting = useSearchableSetting();
  const gt = useGT();
  const { scope } = useSettingsScope();
  const settings = useEnvironmentSettings(environmentId);
  const updateSettings = useUpdateEnvironmentSettings(environmentId);
  const canWriteSettings = useEnvironmentScope(environmentId, AuthSettingsWriteScope);
  const maxBytes = settings.memoryMaxBytes ?? DEFAULT_MEMORY_MAX_BYTES;
  const allProjects = useProjects();
  const projects = allProjects
    .filter((project) => project.environmentId === environmentId && project.archivedAt == null)
    .sort((left, right) => Number(right.pinnedAt != null) - Number(left.pinnedAt != null));

  const scopedProjectId =
    scope.kind === "project" || scope.kind === "checkout"
      ? (scope.members.find((member) => member.environmentId === environmentId)?.id ?? null)
      : null;
  const [selectedOverride, setSelectedOverride] = useState<string | null>(null);
  const activeScope = resolveSelectedMemoryScope({
    selectedOverride,
    scopedProjectId,
    projectIds: projects.map((project) => project.id),
  });
  const activeProject =
    activeScope.kind === "project"
      ? (projects.find((project) => project.id === activeScope.projectId) ?? null)
      : null;
  const globalLabel = gt("Global (applies to all projects)");
  const activeProjectLabel = activeProject
    ? activeProject.isScratch
      ? gt("No project")
      : activeProject.title
    : undefined;
  const selectValue =
    activeScope.kind === "global" ? GLOBAL_MEMORY_SELECT_VALUE : activeScope.projectId;
  const globalMemoryEnabled = isMemoryScopeEnabled(settings, { kind: "global" });
  const activeScopeEnabled = isMemoryScopeEnabled(settings, activeScope);
  const toggleTitle =
    activeScope.kind === "global" ? gt("Load global memories") : gt("Load project memories");
  const toggleDescription =
    activeScope.kind === "global"
      ? gt(
          "Automatically inject global memories into new sessions across all projects. Saved entries stay intact when turned off.",
        )
      : gt(
          "Automatically inject this project's memories into new sessions independently of global memories. Saved entries stay intact when turned off.",
        );

  return (
    <SettingsSection {...setting("project-memories")}>
      <SettingsRow
        title={gt("Memory scope")}
        description={
          activeScope.kind === "global" || activeProject === null
            ? gt("Injected before project memories in every session ({filename}).", {
                filename: GLOBAL_MEMORY_FILENAME,
              })
            : activeProject.workspaceRoot
        }
        control={
          <div className="min-w-56">
            <Select
              value={selectValue}
              onValueChange={(value) => {
                if (value) setSelectedOverride(value);
              }}
            >
              <SelectTrigger size="sm" aria-label={gt("Select memory scope")}>
                <SelectValue>{activeProjectLabel ?? globalLabel}</SelectValue>
              </SelectTrigger>
              <SelectPopup>
                <SelectItem value={GLOBAL_MEMORY_SELECT_VALUE} label={globalLabel}>
                  <span className="flex items-center justify-between gap-2">
                    <span className="block truncate font-medium">{globalLabel}</span>
                    {!globalMemoryEnabled ? <Badge variant="tag">{gt("Off")}</Badge> : null}
                  </span>
                </SelectItem>
                {projects.map((project) => {
                  const title = project.isScratch ? gt("No project") : project.title;
                  const projectEnabled = isMemoryScopeEnabled(settings, {
                    kind: "project",
                    projectId: project.id,
                  });
                  return (
                    <SelectItem key={project.id} value={project.id} label={title}>
                      <span className="flex items-center justify-between gap-2">
                        <span className="block truncate">{title}</span>
                        {!projectEnabled ? <Badge variant="tag">{gt("Off")}</Badge> : null}
                      </span>
                    </SelectItem>
                  );
                })}
              </SelectPopup>
            </Select>
          </div>
        }
      />
      <SettingsRow
        title={toggleTitle}
        description={toggleDescription}
        control={
          <Switch
            checked={activeScopeEnabled}
            disabled={!canWriteSettings}
            aria-label={toggleTitle}
            onCheckedChange={(checked) =>
              updateSettings(buildMemoryScopeEnabledPatch(activeScope, checked))
            }
          />
        }
      />
      <ProjectMemoryWorkspace
        key={`${environmentId}:${selectValue}`}
        environmentId={environmentId}
        scope={activeScope}
        enabled={activeScopeEnabled}
        projectTitle={activeProjectLabel}
        maxBytes={maxBytes}
        canWriteSettings={canWriteSettings}
        onChangeMaxBytes={(nextMaxBytes) => updateSettings({ memoryMaxBytes: nextMaxBytes })}
      />
    </SettingsSection>
  );
}

function ProjectMemoryWorkspace({
  environmentId,
  scope,
  enabled,
  projectTitle,
  maxBytes,
  canWriteSettings,
  onChangeMaxBytes,
}: {
  readonly environmentId: EnvironmentId;
  readonly scope: MemoryScope;
  readonly enabled: boolean;
  readonly projectTitle: string | undefined;
  readonly maxBytes: number;
  readonly canWriteSettings: boolean;
  readonly onChangeMaxBytes: (nextMaxBytes: number) => void;
}) {
  const gt = useGT();
  const memoryQuery = useProjectMemory(environmentId, scope);
  const saveMemory = useSaveProjectMemory();
  const promoteToGlobal = usePromoteProjectMemoryToGlobal();
  const canSave = useAtomValue(projectMemoriesEnvironment.save.permissionAtom(environmentId));
  const canPromote = useAtomValue(
    projectMemoriesEnvironment.promoteToGlobal.permissionAtom(environmentId),
  );
  const [mode, setMode] = useState<ProjectMemoryEditorMode>("cards");
  const [newEntryText, setNewEntryText] = useState("");
  const [saving, setSaving] = useState(false);
  const [promotingCardId, setPromotingCardId] = useState<string | null>(null);
  const [customModeForced, setCustomModeForced] = useState(false);
  const [customKbDraft, setCustomKbDraft] = useState<{
    readonly savedBytes: number;
    readonly raw: string;
  } | null>(null);

  const serverContent = memoryQuery.data?.content ?? "";
  const baselineKey = memoryQuery.data
    ? `${memoryQuery.data.updatedAt ?? "initial"}:${serverContent}`
    : "loading";
  const [draft, setDraft] = useState<{
    readonly baselineKey: string;
    readonly markdown: string;
    readonly cards: ReadonlyArray<ProjectMemoryCard>;
  } | null>(null);

  const activeMarkdown = draft?.baselineKey === baselineKey ? draft.markdown : serverContent;
  const activeCards =
    draft?.baselineKey === baselineKey ? draft.cards : markdownToCards(serverContent);
  const isDirty = memoryQuery.data !== null && activeMarkdown !== serverContent;
  const budget = computeProjectMemoryBudget(activeMarkdown, maxBytes);

  const setFromCards = (nextCards: ReadonlyArray<ProjectMemoryCard>) => {
    setDraft({
      baselineKey,
      cards: nextCards,
      markdown: cardsToMarkdown(nextCards),
    });
  };

  const setFromMarkdown = (nextMarkdown: string) => {
    setDraft({
      baselineKey,
      markdown: nextMarkdown,
      cards: markdownToCards(nextMarkdown),
    });
  };

  const persistContent = async (content: string, truncateToMaxBytes?: boolean) => {
    if (!canSave || saving) return;
    setSaving(true);
    const result = await saveMemory({
      environmentId,
      input: {
        scope,
        ...(scope.kind === "project" ? { projectId: scope.projectId } : {}),
        content,
        ...(truncateToMaxBytes ? { truncateToMaxBytes: true } : {}),
      },
    });
    setSaving(false);
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) {
        toastManager.add({
          type: "error",
          title: gt("Could not save project memories"),
          description: String(squashAtomCommandFailure(result)),
        });
      }
      return;
    }
    setDraft(null);
    toastManager.add({
      type: "success",
      title: gt("Memories saved"),
    });
  };

  const handlePromoteCard = async (card: ProjectMemoryCard) => {
    if (scope.kind !== "project" || !canPromote || saving || promotingCardId !== null) return;
    const cleaned = card.text.replace(/\s+/g, " ").trim();
    if (!cleaned) return;
    setPromotingCardId(card.id);
    const result = await promoteToGlobal({
      environmentId,
      input: { sourceProjectId: scope.projectId, text: cleaned },
    });
    setPromotingCardId(null);
    if (result._tag === "Failure") {
      if (!isAtomCommandInterrupted(result)) {
        toastManager.add({
          type: "error",
          title: gt("Could not promote to global memory"),
          description: String(squashAtomCommandFailure(result)),
        });
      }
      return;
    }
    toastManager.add({
      type: result.value.alreadyExists ? "info" : "success",
      title: result.value.alreadyExists
        ? gt("Rule already exists in global memory")
        : gt("Promoted to global memory"),
    });
  };

  if (memoryQuery.error) {
    return (
      <SettingsRow title={gt("Could not load project memories")} description={memoryQuery.error} />
    );
  }
  if (memoryQuery.data === null) {
    return <SettingsRow title={gt("Loading project memories…")} role="status" />;
  }

  const isCustomCapacity = customModeForced || !isPresetMemoryCapacity(maxBytes);
  const capacitySelectValue = isCustomCapacity ? "custom" : String(maxBytes);
  const defaultCustomKb = String(Math.max(1, Math.round(maxBytes / 1_024)));
  const rawCustomKb = customKbDraft?.savedBytes === maxBytes ? customKbDraft.raw : defaultCustomKb;
  const parsedCustomBytes = parseCustomMemoryCapacityKb(rawCustomKb);
  const customDirty = parsedCustomBytes !== maxBytes;
  const capacityLabel = formatMemoryCapacityKb(budget.maxBytes);

  const commitCustomCapacity = () => {
    if (!canWriteSettings || parsedCustomBytes === null) return;
    onChangeMaxBytes(parsedCustomBytes);
    setCustomKbDraft(null);
    if (isPresetMemoryCapacity(parsedCustomBytes)) setCustomModeForced(false);
  };

  const handleConfirmTrimAndSave = async () => {
    const message = gt(
      "Trim memories to {maxBytes} UTF-8 bytes and save? Trailing lines past the limit will be removed.",
      { maxBytes: budget.maxBytes },
    );
    const confirmed =
      (await requestConfirmDialog(message, { variant: "destructive" })) ?? window.confirm(message);
    if (!confirmed) return;
    await persistContent(trimMemoryToMaxBytes(activeMarkdown, budget.maxBytes), true);
  };

  const handleAddCard = () => {
    if (!newEntryText.trim()) return;
    setFromCards(appendCard(activeCards, newEntryText));
    setNewEntryText("");
  };

  return (
    <div className="space-y-4 border-t border-hairline px-4 py-4">
      {!enabled ? (
        <div
          role="status"
          className="animate-banner-in rounded-xl border border-hairline bg-tray px-3 py-2 text-xs text-text-secondary"
        >
          {scope.kind === "global" ? (
            <T>
              Global memory loading is off. Saved entries are kept and can still be edited, but they
              will not be injected into new sessions until re-enabled.
            </T>
          ) : (
            <T>
              Project memory loading is off for this project. Saved entries are kept and can still
              be edited, but they will not be injected into new sessions until re-enabled.
            </T>
          )}
        </div>
      ) : null}
      <div className="space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
          <span className="font-medium text-foreground">
            <T>Memory budget</T>: {budget.byteLength} / {budget.maxBytes} B ({budget.percentage}%)
          </span>
          <div className="flex flex-wrap items-center gap-2">
            {canWriteSettings && maxBytes !== DEFAULT_MEMORY_MAX_BYTES ? (
              <SettingResetButton
                ariaLabel={gt("Reset memory capacity to default")}
                onClick={() => {
                  setCustomModeForced(false);
                  setCustomKbDraft(null);
                  onChangeMaxBytes(DEFAULT_MEMORY_MAX_BYTES);
                }}
              />
            ) : null}
            <Select
              value={capacitySelectValue}
              disabled={!canWriteSettings}
              onValueChange={(value) => {
                if (!value) return;
                if (value === "custom") {
                  setCustomModeForced(true);
                  return;
                }
                setCustomModeForced(false);
                setCustomKbDraft(null);
                onChangeMaxBytes(Number(value));
              }}
            >
              <SelectTrigger size="sm" aria-label={gt("Memory capacity")}>
                <SelectValue>
                  {isCustomCapacity
                    ? `${gt("Custom")} (${capacityLabel})`
                    : maxBytes === DEFAULT_MEMORY_MAX_BYTES
                      ? gt("4 KB (Default)")
                      : capacityLabel}
                </SelectValue>
              </SelectTrigger>
              <SelectPopup>
                {MEMORY_CAPACITY_PRESETS.map((presetBytes) => {
                  const label =
                    presetBytes === DEFAULT_MEMORY_MAX_BYTES
                      ? gt("4 KB (Default)")
                      : formatMemoryCapacityKb(presetBytes);
                  return (
                    <SelectItem key={presetBytes} value={String(presetBytes)} label={label}>
                      {label}
                    </SelectItem>
                  );
                })}
                <SelectItem value="custom" label={gt("Custom")}>
                  {gt("Custom")}
                </SelectItem>
              </SelectPopup>
            </Select>
            <Badge
              variant={
                budget.status === "exceeded"
                  ? "error"
                  : budget.status === "near_limit"
                    ? "warning"
                    : "tag"
              }
            >
              {budget.status === "exceeded"
                ? gt("Over {limit} limit", { limit: capacityLabel })
                : budget.status === "near_limit"
                  ? gt("Near limit")
                  : gt("Healthy")}
            </Badge>
          </div>
        </div>
        <div className="h-2 w-full overflow-hidden rounded-full bg-muted">
          <div
            style={{ width: `${budget.percentage}%` }}
            className={
              budget.status === "exceeded"
                ? "h-full bg-destructive transition-all"
                : budget.status === "near_limit"
                  ? "h-full bg-warning transition-all"
                  : "h-full bg-primary transition-all"
            }
          />
        </div>
        {isCustomCapacity ? (
          <div className="flex flex-wrap items-center gap-2 pt-1 text-xs">
            <span className="text-muted-foreground">
              <T>Custom capacity (1–64 KB)</T>
            </span>
            <div className="w-20">
              <Input
                type="number"
                nativeInput
                min={1}
                max={64}
                step={1}
                disabled={!canWriteSettings}
                aria-label={gt("Custom memory capacity in KB")}
                value={rawCustomKb}
                onChange={(event) =>
                  setCustomKbDraft({ savedBytes: maxBytes, raw: event.target.value })
                }
                onKeyDown={(event) => {
                  if (isImeComposingKeyEvent(event)) return;
                  if (event.key === "Enter" && customDirty) commitCustomCapacity();
                }}
              />
            </div>
            <span className="text-muted-foreground">KB</span>
            {customDirty ? (
              <Button
                type="button"
                size="xs"
                disabled={!canWriteSettings || parsedCustomBytes === null}
                onClick={commitCustomCapacity}
              >
                <T>Apply</T>
              </Button>
            ) : null}
          </div>
        ) : null}
        {isLargeMemoryCapacityTier(budget.maxBytes) ? (
          <p className="text-xs text-muted-foreground">
            <T>
              Large memory caps (32 KB+) apply separately to global and project scopes, so stacking
              both may use significant context in smaller-window models.
            </T>
          </p>
        ) : null}
        {budget.status === "near_limit" ? (
          <p role="status" className="text-xs text-muted-foreground">
            {gt(
              "Approaching the {maxBytes} B cap ({nearBytes}+ B used). Merge duplicate or outdated rules to keep agent context lean.",
              { maxBytes: budget.maxBytes, nearBytes: budget.nearLimitBytes },
            )}
          </p>
        ) : null}
        {budget.status === "exceeded" ? (
          <div
            role="alert"
            className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-foreground"
          >
            <span>
              {gt(
                "Exceeds the {maxBytes} B limit by {excess} B. Your stored file is preserved intact without data loss, and trailing lines are truncated on line boundaries at injection time until condensed or capacity is raised.",
                {
                  maxBytes: budget.maxBytes,
                  excess: budget.excessBytes,
                },
              )}
            </span>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                size="xs"
                variant="outline"
                disabled={!canSave || saving}
                onClick={() =>
                  setFromMarkdown(trimMemoryToMaxBytes(activeMarkdown, budget.maxBytes))
                }
              >
                <ScissorsIcon className="size-3.5" />
                {gt("Preview trim to {limit}", { limit: capacityLabel })}
              </Button>
              <Button
                type="button"
                size="xs"
                variant="destructive"
                disabled={!canSave || saving}
                onClick={() => void handleConfirmTrimAndSave()}
              >
                <T>Confirm trim & save</T>
              </Button>
            </div>
          </div>
        ) : null}
      </div>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <Label>
          <T>Editor mode</T>
        </Label>
        <ToggleGroup
          aria-label={gt("Project memory editor mode")}
          variant="segmented"
          value={[mode]}
          onValueChange={(values) => {
            const nextMode = values[0] as ProjectMemoryEditorMode | undefined;
            if (nextMode !== "cards" && nextMode !== "markdown") return;
            if (nextMode === "markdown" && mode === "cards" && isDirty) {
              setFromCards(activeCards);
            } else if (nextMode === "cards" && mode === "markdown") {
              setDraft({
                baselineKey,
                markdown: activeMarkdown,
                cards: markdownToCards(activeMarkdown),
              });
            }
            setMode(nextMode);
          }}
        >
          <Toggle value="cards">
            <T>Cards</T>
          </Toggle>
          <Toggle value="markdown">
            <T>Markdown</T>
          </Toggle>
        </ToggleGroup>
      </div>

      {mode === "cards" ? (
        <div className="space-y-3">
          <div className="flex items-center gap-2">
            <div className="min-w-0 flex-1">
              <Input
                placeholder={gt("Add a single-line project lesson or rule…")}
                disabled={!canSave || saving}
                value={newEntryText}
                onChange={(event) => setNewEntryText(event.target.value)}
                onKeyDown={(event) => {
                  if (isImeComposingKeyEvent(event)) return;
                  if (event.key === "Enter") {
                    event.preventDefault();
                    handleAddCard();
                  }
                }}
              />
            </div>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={!canSave || saving || !newEntryText.trim()}
              onClick={handleAddCard}
            >
              <PlusIcon className="size-3.5" />
              <T>Add</T>
            </Button>
          </div>

          {activeCards.length === 0 ? (
            <p className="py-3 text-center text-xs text-muted-foreground">
              <T>No memory entries yet. Add project conventions or pitfalls above.</T>
            </p>
          ) : (
            <div className="space-y-2">
              {activeCards.map((card, index) => (
                <div
                  key={card.id}
                  className="flex items-center gap-2 rounded-md border bg-background/60 px-2.5 py-2"
                >
                  <Badge variant="tag">#{index + 1}</Badge>
                  <div className="min-w-0 flex-1">
                    <Input
                      disabled={!canSave || saving}
                      aria-label={gt("Memory entry {index}", { index: index + 1 })}
                      value={card.text}
                      onChange={(event) =>
                        setFromCards(updateCard(activeCards, card.id, event.target.value))
                      }
                    />
                  </div>
                  <div className="flex items-center gap-1">
                    {scope.kind === "project" ? (
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        disabled={
                          !canPromote || saving || promotingCardId !== null || !card.text.trim()
                        }
                        onClick={() => void handlePromoteCard(card)}
                      >
                        <GlobeIcon className="size-3.5" />
                        <T>Promote to global</T>
                      </Button>
                    ) : null}
                    <Button
                      type="button"
                      size="icon-xs"
                      variant="ghost"
                      disabled={!canSave || saving || index === 0}
                      aria-label={gt("Move entry up")}
                      onClick={() => setFromCards(moveCard(activeCards, index, -1))}
                    >
                      <ArrowUpIcon className="size-3.5" />
                    </Button>
                    <Button
                      type="button"
                      size="icon-xs"
                      variant="ghost"
                      disabled={!canSave || saving || index === activeCards.length - 1}
                      aria-label={gt("Move entry down")}
                      onClick={() => setFromCards(moveCard(activeCards, index, 1))}
                    >
                      <ArrowDownIcon className="size-3.5" />
                    </Button>
                    <Button
                      type="button"
                      size="icon-xs"
                      variant="ghost"
                      disabled={!canSave || saving}
                      aria-label={gt("Delete entry")}
                      onClick={() => setFromCards(removeCard(activeCards, card.id))}
                    >
                      <Trash2Icon className="size-3.5" />
                    </Button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      ) : (
        <div className="space-y-1.5">
          <Label htmlFor="project-memory-markdown">
            <T>Markdown source</T>
          </Label>
          <Textarea
            id="project-memory-markdown"
            rows={12}
            disabled={!canSave || saving}
            placeholder={gt(
              "- Prefer Effect.fn for reusable service methods\n- Run check:changed before pushing",
            )}
            value={activeMarkdown}
            onChange={(event) => setFromMarkdown(event.target.value)}
          />
        </div>
      )}

      <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
        <Button
          type="button"
          size="sm"
          variant="outline"
          onClick={() =>
            downloadMarkdownFile(buildMemoryExportFilename(scope, projectTitle), activeMarkdown)
          }
        >
          <DownloadIcon className="size-3.5" />
          <T>Export .md</T>
        </Button>

        <div className="flex items-center gap-2">
          {isDirty ? (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={saving}
              onClick={() => setDraft(null)}
            >
              <T>Discard</T>
            </Button>
          ) : null}
          <Button
            type="button"
            size="sm"
            disabled={!canSave || saving || !isDirty || budget.status === "exceeded"}
            onClick={() => void persistContent(activeMarkdown)}
          >
            {saving ? gt("Saving…") : gt("Save memories")}
          </Button>
        </div>
      </div>
    </div>
  );
}
