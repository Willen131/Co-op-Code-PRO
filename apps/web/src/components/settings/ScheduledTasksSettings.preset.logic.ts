import {
  DEFAULT_SCHEDULED_TASK_IDLE_DELAY_SECONDS,
  type AgentPreset,
  type ScheduledTask,
} from "@coop-code/contracts";
import { msg } from "gt-react";

import { m, type MessageResolver } from "../../i18n/messages";
import { scheduleLabel, type DraftState } from "./scheduledTasksSettings.logic";

export const NONE_PRESET_SELECT_VALUE = " none";

type TaskAccess = Pick<DraftState, "workspaceMode" | "runtimeMode" | "interactionMode">;

export function resolveScheduledTaskAccess(
  draft: TaskAccess,
  preset: AgentPreset | undefined,
): TaskAccess {
  if (preset?.readOnly) {
    return { workspaceMode: "root", runtimeMode: "approval-required", interactionMode: "plan" };
  }
  return draft;
}

export interface ScheduledTaskPresetDraftFields {
  readonly isLocalGitCommit: boolean;
  readonly idleDelaySeconds: string;
  readonly presetId: string;
  readonly silentOnPass: boolean;
}

type ScheduledTaskPresetValidationError =
  | "no_readonly_presets"
  | "readonly_preset_required"
  | "preset_not_readonly"
  | "preset_not_found"
  | "invalid_idle_delay";

type ScheduledTaskPresetValidationResult =
  | {
      readonly valid: true;
      readonly requiresReadOnlyPreset: boolean;
      readonly preset: AgentPreset | null;
      readonly idleDelaySeconds: number;
    }
  | {
      readonly valid: false;
      readonly requiresReadOnlyPreset: boolean;
      readonly error: ScheduledTaskPresetValidationError;
    };

export function taskToPresetDraftFields(
  task: ScheduledTask | null,
): ScheduledTaskPresetDraftFields {
  return {
    isLocalGitCommit:
      task !== null &&
      (task.schedule.type === "local_event" || task.localEventKind === "git.commit"),
    idleDelaySeconds: String(task?.idleDelaySeconds ?? DEFAULT_SCHEDULED_TASK_IDLE_DELAY_SECONDS),
    presetId: task?.presetId ?? "",
    silentOnPass: task?.silentOnPass === true,
  };
}

export function normalizeTaskForBaseDraft(task: ScheduledTask): ScheduledTask {
  return task.schedule.type === "local_event"
    ? { ...task, schedule: { type: "fixed_time", timeOfDay: "09:00" } }
    : task;
}

export function formatScheduledTaskRowSchedule(
  task: ScheduledTask,
  timeZone: string | undefined,
  resolve: MessageResolver = m,
  locale?: string,
): string {
  if (task.schedule.type === "local_event") {
    return resolve(
      msg("On Git commit ({seconds}s idle)", {
        seconds: task.idleDelaySeconds ?? DEFAULT_SCHEDULED_TASK_IDLE_DELAY_SECONDS,
      }),
    );
  }
  return scheduleLabel(task.schedule, timeZone, task.nextRunAt, resolve, locale);
}

export function selectablePresetsForScheduledTask(
  presets: ReadonlyArray<AgentPreset>,
  requiresReadOnlyPreset: boolean,
): ReadonlyArray<AgentPreset> {
  return requiresReadOnlyPreset ? presets.filter((preset) => preset.readOnly) : presets;
}

export function applySilentOrLocalCommitToggle(
  current: ScheduledTaskPresetDraftFields,
  patch: Partial<Pick<ScheduledTaskPresetDraftFields, "isLocalGitCommit" | "silentOnPass">>,
  presets: ReadonlyArray<AgentPreset>,
): ScheduledTaskPresetDraftFields {
  const next = { ...current, ...patch };
  const requiresReadOnly = next.isLocalGitCommit || next.silentOnPass;
  if (!requiresReadOnly) return next;
  const selected = presets.find((preset) => preset.id === next.presetId.trim());
  if (selected?.readOnly) return next;
  const firstReadOnly = presets.find((preset) => preset.readOnly);
  return { ...next, presetId: firstReadOnly?.id ?? "" };
}

export function validateScheduledTaskPresetBinding(
  fields: ScheduledTaskPresetDraftFields,
  presets: ReadonlyArray<AgentPreset>,
): ScheduledTaskPresetValidationResult {
  const requiresReadOnlyPreset = fields.isLocalGitCommit || fields.silentOnPass;
  const rawDelay = fields.idleDelaySeconds.trim();
  const parsedDelay =
    rawDelay === "" ? DEFAULT_SCHEDULED_TASK_IDLE_DELAY_SECONDS : Number(rawDelay);
  if (
    fields.isLocalGitCommit &&
    (!Number.isSafeInteger(parsedDelay) || parsedDelay < 0 || parsedDelay > 3600)
  ) {
    return { valid: false, requiresReadOnlyPreset, error: "invalid_idle_delay" };
  }
  const trimmedId = fields.presetId.trim();
  const selectedPreset = trimmedId
    ? (presets.find((preset) => preset.id === trimmedId) ?? null)
    : null;
  if (requiresReadOnlyPreset) {
    const hasReadOnly = presets.some((preset) => preset.readOnly);
    if (!hasReadOnly)
      return { valid: false, requiresReadOnlyPreset: true, error: "no_readonly_presets" };
    if (!trimmedId)
      return { valid: false, requiresReadOnlyPreset: true, error: "readonly_preset_required" };
    if (!selectedPreset)
      return { valid: false, requiresReadOnlyPreset: true, error: "preset_not_found" };
    if (!selectedPreset.readOnly) {
      return { valid: false, requiresReadOnlyPreset: true, error: "preset_not_readonly" };
    }
  } else if (trimmedId && !selectedPreset) {
    return { valid: false, requiresReadOnlyPreset: false, error: "preset_not_found" };
  }
  return {
    valid: true,
    requiresReadOnlyPreset,
    preset: selectedPreset,
    idleDelaySeconds: Number.isSafeInteger(parsedDelay)
      ? parsedDelay
      : DEFAULT_SCHEDULED_TASK_IDLE_DELAY_SECONDS,
  };
}
