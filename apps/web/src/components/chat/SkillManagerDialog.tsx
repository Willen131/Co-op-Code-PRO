import type {
  ProviderManagedSkillRow,
  ProviderSkillDetail,
  SkillDetailPayload,
} from "@coop-code/contracts";
import * as Cause from "effect/Cause";
import { AsyncResult } from "effect/reactivity";
import { msg, useGT, useMessages } from "gt-react";
import {
  EyeIcon,
  FileTextIcon,
  FolderOpenIcon,
  InfoIcon,
  MoreHorizontalIcon,
  Trash2Icon,
} from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { isMobileAccessView } from "../../environments/primary/target";
import { useEnvironmentSessionState } from "../../state/session";
import { useStableCallback } from "../../hooks/useStableCallback";
import { serverEnvironment } from "../../state/server";
import { useAtomCommand } from "../../state/use-atom-command";
import { Button } from "../ui/button";
import { Dialog, DialogDescription, DialogHeader, DialogPopup, DialogTitle } from "../ui/dialog";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../ui/menu";
import { Switch } from "../ui/switch";
import { Toggle, ToggleGroup } from "../ui/toggle-group";
import {
  SkillDetailPane,
  type SkillBundledFileContent,
  type SkillRowItem,
} from "./SkillDetailPane";
import {
  formatSkillUsageSummary,
  mergeSkillUsageMetadata,
  readOptionalSkillUsage,
} from "./skillManager.logic";
import type { ThreadDetailsUsageInput } from "./ThreadDetailsUsage";

type SkillStatusFilter = "all" | "enabled" | "disabled";

function skillKey(skill: SkillRowItem): string {
  return skill.path || skill.name;
}

function isSkillDetailPayload(value: unknown): value is SkillDetailPayload {
  return Boolean(
    value &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    "rawContent" in value &&
    "bodyMarkdown" in value,
  );
}

function formatErrorMessage(cause: unknown, fallback: string): string {
  const err = Cause.isCause(cause) ? Cause.squash(cause) : cause;
  return err instanceof Error && err.message ? err.message : fallback;
}

function formatSkillDate(updatedAtMs?: number | null): string {
  if (!updatedAtMs) return "";
  try {
    return new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" }).format(
      new Date(updatedAtMs),
    );
  } catch {
    return "";
  }
}

function formatSubtitle(skill: SkillRowItem): string {
  const scopeLabel = skill.scope ? skill.scope.charAt(0).toUpperCase() + skill.scope.slice(1) : "";
  const desc = skill.shortDescription || skill.description || "";
  if (scopeLabel && desc) return `${scopeLabel} · ${desc}`;
  return scopeLabel || desc;
}

export function ContextSkillManager({
  details,
  close,
  initialSkillKey,
}: {
  readonly details: ThreadDetailsUsageInput;
  readonly close: () => void;
  readonly initialSkillKey?: string | null | undefined;
}) {
  const gt = useGT();
  const messages = useMessages();
  const { skills, environmentId, providerInstanceId, gitCwd, workspaceRoot } = details;
  const session = useEnvironmentSessionState(environmentId ?? null);
  const mobile = isMobileAccessView(session.data);
  const cwd = mobile ? "" : gitCwd || workspaceRoot || "";
  const bridge = mobile ? undefined : window.desktopBridge;
  const hasDesktopBridge = Boolean(bridge?.manageSkills && environmentId && cwd);
  const canUseServerRpc = Boolean(environmentId && providerInstanceId);

  const [managedRows, setRows] = useState<readonly SkillRowItem[] | null>();
  const [query, setQuery] = useState("");
  const [filter, setFilter] = useState<SkillStatusFilter>("all");
  const [selectedKey, setSelectedKey] = useState<string | null>(() => initialSkillKey ?? null);
  const [detailState, setDetailState] = useState<{
    readonly key: string;
    readonly detail: SkillDetailPayload | ProviderSkillDetail | null;
    readonly error: string | null;
  } | null>(null);
  const [pendingDelete, setPendingDelete] = useState<SkillRowItem | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  const task = useRef(false);
  const listScrollRef = useRef<HTMLDivElement | null>(null);
  const savedScrollTop = useRef(0);
  const rpcUsageRowsRef = useRef<ReadonlyArray<ProviderManagedSkillRow>>([]);

  const refresh = useAtomCommand(serverEnvironment.refreshProviders, {
    reportFailure: false,
    reportDefect: false,
  });
  const listSkillsRpc = useAtomCommand(serverEnvironment.listProviderSkills, {
    reportFailure: false,
    reportDefect: false,
  });
  const listSkillsStable = useStableCallback(listSkillsRpc);
  const readSkillDetailRpc = useAtomCommand(serverEnvironment.readProviderSkillDetail, {
    reportFailure: false,
    reportDefect: false,
  });
  const readSkillDetailStable = useStableCallback(readSkillDetailRpc);
  const readSkillBundledFileRpc = useAtomCommand(serverEnvironment.readProviderSkillBundledFile, {
    reportFailure: false,
    reportDefect: false,
  });

  const readOnly: readonly SkillRowItem[] = (skills || []).map((skill) => ({
    name: skill.name,
    displayName: skill.displayName,
    path: skill.path,
    description: skill.description,
    shortDescription: skill.shortDescription,
    scope: skill.scope,
    enabled: skill.enabled !== false,
    ...readOptionalSkillUsage(skill),
  }));

  const rows =
    (!hasDesktopBridge && !canUseServerRpc) || managedRows === null
      ? readOnly
      : (managedRows ?? null);

  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    if (bridge?.manageSkills && cwd && environmentId) {
      const desktopListPromise = bridge.manageSkills({
        environmentId,
        cwd,
        provider: providerInstanceId ?? null,
        action: "list",
        skills,
      });
      const rpcListPromise: Promise<ReadonlyArray<ProviderManagedSkillRow>> = providerInstanceId
        ? listSkillsStable({
            environmentId,
            input: { instanceId: providerInstanceId, cwd },
          })
            .then((result) => (AsyncResult.isSuccess(result) ? result.value.skills : []))
            .catch(() => [])
        : Promise.resolve([]);
      void Promise.all([desktopListPromise, rpcListPromise]).then(
        ([result, rpcSkills]) => {
          if (signal.aborted) return;
          rpcUsageRowsRef.current = rpcSkills;
          setRows(Array.isArray(result) ? mergeSkillUsageMetadata(result, rpcSkills) : null);
        },
        (failure: unknown) => {
          if (!signal.aborted) {
            setRows(null);
            setError(failure instanceof Error ? failure.message : String(failure));
          }
        },
      );
    } else if (environmentId && providerInstanceId) {
      void listSkillsStable({
        environmentId,
        input: { instanceId: providerInstanceId, ...(cwd ? { cwd } : {}) },
      }).then((result) => {
        if (signal.aborted) return;
        if (AsyncResult.isSuccess(result)) {
          rpcUsageRowsRef.current = result.value.skills;
          setRows(
            result.value.skills.map((item) => ({
              name: item.name,
              displayName: item.displayName,
              path: item.path,
              description: item.description,
              shortDescription: item.shortDescription,
              scope: item.scope,
              enabled: item.enabled,
              updatedAtMs: item.updatedAtMs,
              ...readOptionalSkillUsage(item),
              manageable: false,
              canToggle: false,
            })),
          );
          return;
        }
        setRows(null);
        setError(formatErrorMessage(result.cause, ""));
      });
    }
    return () => {
      controller.abort();
    };
  }, [bridge, environmentId, cwd, providerInstanceId, skills, listSkillsStable]);

  useEffect(() => {
    if (selectedKey === null && listScrollRef.current) {
      listScrollRef.current.scrollTop = savedScrollTop.current;
    }
  }, [selectedKey]);

  const selectedSkill =
    !mobile && selectedKey
      ? ((rows || []).find(
          (row) =>
            skillKey(row) === selectedKey || row.path === selectedKey || row.name === selectedKey,
        ) ?? null)
      : null;
  const selectedSkillKey = selectedSkill ? skillKey(selectedSkill) : null;
  const canLoadDetail = Boolean(
    selectedSkill && (hasDesktopBridge || (canUseServerRpc && selectedSkill.path)),
  );
  const activeDetail =
    selectedSkillKey && detailState?.key === selectedSkillKey ? detailState : null;
  const detailLoading = Boolean(canLoadDetail && !activeDetail);

  useEffect(() => {
    if (!selectedSkill || !selectedSkillKey) return;
    const controller = new AbortController();
    const { signal } = controller;
    const loadFromRpc = () => {
      if (!environmentId || !providerInstanceId || !selectedSkill.path) {
        if (!signal.aborted) setDetailState({ key: selectedSkillKey, detail: null, error: null });
        return;
      }
      void readSkillDetailStable({
        environmentId,
        input: {
          instanceId: providerInstanceId,
          ...(cwd ? { cwd } : {}),
          skillPath: selectedSkill.path,
        },
      }).then((result) => {
        if (signal.aborted) return;
        if (AsyncResult.isSuccess(result)) {
          setDetailState({ key: selectedSkillKey, detail: result.value, error: null });
        } else {
          setDetailState({
            key: selectedSkillKey,
            detail: null,
            error: formatErrorMessage(result.cause, ""),
          });
        }
      });
    };
    if (bridge?.manageSkills && environmentId && cwd) {
      void bridge
        .manageSkills({
          environmentId,
          cwd,
          provider: providerInstanceId ?? null,
          action: "detail",
          skill: selectedSkill,
        })
        .then(
          (result) => {
            if (signal.aborted) return;
            if (isSkillDetailPayload(result)) {
              setDetailState({ key: selectedSkillKey, detail: result, error: null });
              return;
            }
            loadFromRpc();
          },
          () => {
            if (!signal.aborted) loadFromRpc();
          },
        );
    } else {
      loadFromRpc();
    }
    return () => {
      controller.abort();
    };
  }, [
    bridge,
    cwd,
    environmentId,
    providerInstanceId,
    readSkillDetailStable,
    selectedSkill,
    selectedSkillKey,
  ]);

  function openDetail(skill: SkillRowItem) {
    savedScrollTop.current = listScrollRef.current?.scrollTop ?? 0;
    setSelectedKey(skillKey(skill));
    setPendingDelete(null);
  }

  function readBundledFile(
    skill: SkillRowItem,
    relativePath: string,
  ): Promise<SkillBundledFileContent | null> {
    if (mobile || !environmentId || !providerInstanceId || !skill.path)
      return Promise.resolve(null);
    return readSkillBundledFileRpc({
      environmentId,
      input: {
        instanceId: providerInstanceId,
        ...(cwd ? { cwd } : {}),
        skillPath: skill.path,
        relativePath,
      },
    }).then((result) => (AsyncResult.isSuccess(result) ? result.value : null));
  }

  function closeDetail() {
    setSelectedKey(null);
  }

  function revealSkill(skill: SkillRowItem) {
    if (!bridge?.manageSkills || !environmentId || !cwd) return;
    void bridge.manageSkills({
      environmentId,
      cwd,
      provider: providerInstanceId ?? null,
      action: "reveal",
      skill,
    });
  }

  async function change(skill: SkillRowItem, action: "enable" | "disable" | "trash") {
    const manageSkills = bridge?.manageSkills;
    if (task.current || !manageSkills || !environmentId || !cwd) return;
    task.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    const updateSkill = async () => {
      const requestBase = { environmentId, cwd, provider: providerInstanceId ?? null };
      const changed = await manageSkills({ ...requestBase, action, skill });
      if (!changed) return;
      const candidates = (rows || []).filter((row) => row.path !== skill.path);
      if (action !== "trash") {
        candidates.push({ ...skill, enabled: action === "enable" });
      }
      const nextRows = await manageSkills({ ...requestBase, action: "list", skills: candidates });
      setRows(
        Array.isArray(nextRows)
          ? mergeSkillUsageMetadata(nextRows, rpcUsageRowsRef.current)
          : candidates,
      );
      const changedKey = skillKey(skill);
      if (selectedSkillKey === changedKey) {
        if (action === "trash") {
          closeDetail();
        } else {
          setDetailState((prev) =>
            prev && prev.key === changedKey && prev.detail
              ? { ...prev, detail: { ...prev.detail, enabled: action === "enable" } }
              : prev,
          );
        }
      }
      const result =
        providerInstanceId &&
        (await refresh({
          environmentId,
          input: { instanceId: providerInstanceId, cwd, fresh: true },
        }));
      setNotice(
        result && result._tag === "Success"
          ? msg("Skills updated. Start a new thread to reload them.")
          : msg("Skill files updated. Start a new thread to reload them."),
      );
    };
    return updateSkill()
      .catch((failure: unknown) => {
        setError(
          failure instanceof Error && failure.message
            ? failure.message
            : gt("Could not update the skill."),
        );
      })
      .finally(() => {
        task.current = false;
        setBusy(false);
      });
  }

  const term = query.trim().toLowerCase();
  const shown = (rows || []).filter((skill) => {
    if (filter === "enabled" && !skill.enabled) return false;
    if (filter === "disabled" && skill.enabled) return false;
    if (!term) return true;
    return [skill.name, skill.shortDescription, skill.description, skill.scope].some((value) =>
      value?.toLowerCase().includes(term),
    );
  });

  function renderRow(skill: SkillRowItem) {
    const subtitle = formatSubtitle(skill);
    const usageSummary = formatSkillUsageSummary(
      { usageCount: skill.usageCount, lastUsedAt: skill.lastUsedAt },
      messages,
    );
    const dateText = formatSkillDate(skill.updatedAtMs);
    const canReveal = Boolean(bridge?.manageSkills && environmentId && cwd && skill.path);

    return (
      <li
        key={skillKey(skill)}
        onClick={mobile ? undefined : () => openDetail(skill)}
        className={
          mobile
            ? "flex items-center gap-3 px-3 py-2.5"
            : "flex cursor-pointer items-center gap-3 rounded-xl px-3 py-2.5 transition-colors duration-120 hover:bg-sidebar-row-hover"
        }
      >
        <div className="flex size-9 shrink-0 items-center justify-center rounded-lg border border-hairline bg-subcard">
          <FileTextIcon className="size-4 text-muted-foreground" />
        </div>

        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-medium text-foreground">{skill.name}</div>
          {subtitle ? (
            <p className="mt-0.5 truncate text-xs text-muted-foreground">{subtitle}</p>
          ) : null}
          {usageSummary.combined ? (
            <p
              data-slot="skill-usage-meta"
              className="mt-0.5 truncate text-2xs tabular-nums text-muted-foreground"
            >
              {usageSummary.combined}
            </p>
          ) : null}
        </div>

        <div
          className="flex shrink-0 items-center gap-2.5"
          onClick={(event) => event.stopPropagation()}
        >
          {dateText ? (
            <span className="text-xs text-muted-foreground tabular-nums">{dateText}</span>
          ) : null}

          {!mobile && skill.manageable ? (
            <Switch
              size="sm"
              aria-label={skill.name}
              checked={skill.enabled}
              disabled={busy || !skill.canToggle}
              aria-description={
                skill.canToggle
                  ? skill.enabled
                    ? gt("Enabled")
                    : gt("Disabled")
                  : gt("Controlled by the agent configuration")
              }
              onCheckedChange={() => void change(skill, skill.enabled ? "disable" : "enable")}
            />
          ) : (
            <span className="px-1.5 text-xs text-muted-foreground">{gt("Read only")}</span>
          )}

          {!mobile ? (
            <Menu>
              <MenuTrigger
                render={
                  <button
                    type="button"
                    aria-label={gt("More actions for {name}", { name: skill.name })}
                    className="inline-flex size-7 items-center justify-center rounded-md text-muted-foreground transition-colors duration-120 hover:bg-track-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring focus-visible:outline-none"
                  />
                }
              >
                <MoreHorizontalIcon className="size-4" />
              </MenuTrigger>
              <MenuPopup align="end" width="content">
                <MenuItem onClick={() => openDetail(skill)}>
                  <EyeIcon className="size-3.5" />
                  <span>{gt("View details")}</span>
                </MenuItem>
                {canReveal ? (
                  <MenuItem onClick={() => revealSkill(skill)}>
                    <FolderOpenIcon className="size-3.5" />
                    <span>{gt("Show in folder")}</span>
                  </MenuItem>
                ) : null}
                {skill.manageable ? (
                  <MenuItem
                    variant="destructive"
                    disabled={busy}
                    onClick={() => setPendingDelete(skill)}
                  >
                    <Trash2Icon className="size-3.5" />
                    <span>{gt("Delete skill")}</span>
                  </MenuItem>
                ) : null}
              </MenuPopup>
            </Menu>
          ) : null}
        </div>
      </li>
    );
  }

  function renderGroup(enabled: boolean) {
    const matching = shown.filter((skill) => skill.enabled === enabled);
    if (!matching.length) return null;
    return (
      <section className="mb-3 last:mb-0">
        <h3 className="flex items-center gap-2 px-3 py-2 text-xs font-medium text-muted-foreground">
          <span>{enabled ? gt("Enabled") : gt("Disabled")}</span>
          <span className="inline-flex min-w-5 items-center justify-center rounded-full bg-tray px-1.5 py-0.5 text-xs font-medium text-muted-foreground tabular-nums">
            {matching.length}
          </span>
        </h3>
        <ul className="space-y-0.5">{matching.map(renderRow)}</ul>
      </section>
    );
  }

  const filterOptions: ReadonlyArray<{ readonly id: SkillStatusFilter; readonly label: string }> = [
    { id: "all", label: gt("All") },
    { id: "enabled", label: gt("Enabled") },
    { id: "disabled", label: gt("Disabled") },
  ];

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogPopup className="max-w-2xl">
        <div
          data-slot="skill-manager-dialog"
          className="flex min-h-0 flex-1 flex-col overflow-hidden [&>[data-slot=dialog-header]]:pe-14"
        >
          {selectedSkill ? (
            <>
              <DialogTitle className="sr-only">{selectedSkill.name}</DialogTitle>
              <SkillDetailPane
                skill={selectedSkill}
                detail={activeDetail?.detail ?? null}
                errorMessage={
                  activeDetail && !activeDetail.detail
                    ? activeDetail.error || gt("Skill file preview is unavailable.")
                    : null
                }
                loading={detailLoading}
                busy={busy}
                onBack={closeDetail}
                onToggle={
                  selectedSkill.manageable
                    ? () => void change(selectedSkill, selectedSkill.enabled ? "disable" : "enable")
                    : undefined
                }
                onReveal={
                  bridge?.manageSkills && environmentId && cwd && selectedSkill.path
                    ? () => revealSkill(selectedSkill)
                    : undefined
                }
                onDelete={
                  selectedSkill.manageable ? () => void change(selectedSkill, "trash") : undefined
                }
                onReadBundledFile={
                  canUseServerRpc && selectedSkill.path
                    ? (relativePath) => readBundledFile(selectedSkill, relativePath)
                    : undefined
                }
              />
            </>
          ) : (
            <>
              <DialogHeader>
                <DialogTitle>{gt("Skills")}</DialogTitle>
                <DialogDescription>{providerInstanceId || gt("Current thread")}</DialogDescription>
                <p
                  data-slot="skill-silent-injection-note"
                  className="mt-1 flex items-start gap-1.5 text-2xs text-muted-foreground"
                >
                  <InfoIcon aria-hidden="true" className="mt-0.5 size-3 shrink-0" />
                  <span>
                    {gt(
                      "Usage counts reflect observed skill triggers. Skills injected silently by a provider runtime may not appear as tool calls.",
                    )}
                  </span>
                </p>

                <div className="mt-2.5 flex flex-wrap items-center gap-2">
                  <input
                    type="search"
                    value={query}
                    onChange={(event) => setQuery(event.currentTarget.value)}
                    className="h-8 min-w-0 flex-1 rounded-lg border border-hairline bg-subcard px-3 text-sm text-foreground placeholder:text-muted-foreground focus-visible:border-border-strong focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring/40 focus-visible:outline-none"
                    placeholder={gt("Search skills")}
                    aria-label={gt("Search skills")}
                  />
                  <ToggleGroup
                    aria-label={gt("Skills")}
                    className="shrink-0"
                    value={[filter]}
                    onValueChange={(next) => {
                      const value = filterOptions.find((option) => option.id === next[0]);
                      if (value) setFilter(value.id);
                    }}
                  >
                    {filterOptions.map((option) => (
                      <Toggle key={option.id} value={option.id}>
                        {option.label}
                      </Toggle>
                    ))}
                  </ToggleGroup>
                </div>

                {!mobile && pendingDelete ? (
                  <div className="mt-2 flex items-center justify-between gap-3 rounded-xl bg-destructive/8 px-3 py-2 text-xs inset-ring inset-ring-destructive/24">
                    <span className="truncate text-foreground">
                      {gt("Move {name} to trash?", { name: pendingDelete.name })}
                    </span>
                    <div className="flex shrink-0 items-center gap-2">
                      <Button
                        type="button"
                        size="xs"
                        variant="ghost"
                        onClick={() => setPendingDelete(null)}
                      >
                        {gt("Cancel")}
                      </Button>
                      <Button
                        type="button"
                        size="xs"
                        variant="destructive"
                        disabled={busy}
                        onClick={() => {
                          const target = pendingDelete;
                          setPendingDelete(null);
                          void change(target, "trash");
                        }}
                      >
                        {gt("Delete")}
                      </Button>
                    </div>
                  </div>
                ) : null}

                {error ? (
                  <p role="alert" className="text-xs text-destructive-foreground">
                    {error}
                  </p>
                ) : null}
                {notice ? (
                  <p role="status" className="text-xs text-muted-foreground">
                    {messages(notice)}
                  </p>
                ) : null}
              </DialogHeader>

              <div
                ref={listScrollRef}
                className="overflow-y-auto overscroll-contain px-4 pb-5"
                style={{ maxHeight: "min(58vh, 620px)" }}
              >
                {shown.length ? renderGroup(true) : null}
                {shown.length ? renderGroup(false) : null}
                {!shown.length ? (
                  <p className="rounded-xl bg-tray px-3 py-6 text-center text-sm text-muted-foreground">
                    {rows === null
                      ? gt("Loading skills…")
                      : term || filter !== "all"
                        ? gt("No matching skills")
                        : gt("No skills in this thread")}
                  </p>
                ) : null}
              </div>
            </>
          )}
        </div>
      </DialogPopup>
    </Dialog>
  );
}
