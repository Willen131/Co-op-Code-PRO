import * as DateTime from "effect/DateTime";
import {
  toolCallLines,
  turnItemDetailRevision,
  turnItemNeedsDetailFetch,
  turnItemOutputText,
} from "@coop-code/client-runtime/work-log/item-detail";

import { unwrapDynamicToolFields } from "../coopGatewayTool.logic";
import type {
  TelemetryDialogTurnItem,
  TelemetryJumpTarget,
  ToolDistributionBucket,
} from "../composerTelemetryDialog.logic";
import { estimateTokensForValues } from "./telemetryEstimate";

function estimateStepTokens(payload: unknown, output: unknown, fallback: number): number {
  const estimated = estimateTokensForValues(payload, output);
  return estimated > 0 ? estimated : fallback;
}

function resolveStepDurationMs(
  item: TelemetryDialogTurnItem,
  fallback: number | null,
): number | null {
  if (!item.startedAt || !item.completedAt) return fallback;
  const start = DateTime.toEpochMillis(item.startedAt);
  const end = DateTime.toEpochMillis(item.completedAt);
  return Number.isFinite(start) && Number.isFinite(end) && end >= start ? end - start : fallback;
}

export type TelemetryFetchableStepItem = Extract<
  TelemetryDialogTurnItem,
  { readonly type: "command_execution" | "dynamic_tool" }
>;

export function resolveFetchableStepItem(
  item: TelemetryDialogTurnItem | null,
): TelemetryFetchableStepItem | null {
  if (!item || (item.type !== "command_execution" && item.type !== "dynamic_tool")) {
    return null;
  }
  return turnItemNeedsDetailFetch(item) ? item : null;
}

export function stepItemDetailRevision(item: TelemetryFetchableStepItem): string {
  return turnItemDetailRevision(item);
}

export interface TelemetrySelectedStep {
  readonly itemId: string;
  readonly stepOrdinal: number;
  readonly turnOrdinal: number | null;
  readonly bucketId: ToolDistributionBucket["id"];
  readonly toolName: string;
  readonly label: string;
  readonly durationMs: number | null;
  readonly estimatedTokens: number;
  readonly failed: boolean;
  readonly exitCode: number | null;
  readonly omitted?: boolean | undefined;
  readonly jumpTarget: TelemetryJumpTarget;
}

export interface TelemetryStepChangedFile {
  readonly path: string;
  readonly operation?: string | undefined;
}

export interface TelemetryStepDetailView {
  readonly status: string | null;
  readonly failed: boolean;
  readonly exitCode: number | null;
  readonly durationMs: number | null;
  readonly estimatedTokens: number;
  readonly omitted: boolean;
  readonly command: string | null;
  readonly args: ReadonlyArray<readonly [string, string]> | null;
  readonly argsText: string | null;
  readonly changedFiles: readonly TelemetryStepChangedFile[];
  readonly diffText: string | null;
  readonly outputText: string | null;
  readonly needsDetailFetch: boolean;
}

function resolveFileChanges(
  item: Extract<TelemetryDialogTurnItem, { readonly type: "file_change" }>,
): readonly TelemetryStepChangedFile[] {
  if (item.changes && item.changes.length > 0) {
    return item.changes.map((change) => ({ path: change.path, operation: change.operation }));
  }
  return item.fileName ? [{ path: item.fileName }] : [];
}

export function buildTelemetryStepDetail(
  item: TelemetryDialogTurnItem | null,
  meta: TelemetrySelectedStep,
): TelemetryStepDetailView {
  if (!item) {
    return {
      status: meta.failed ? "failed" : null,
      failed: meta.failed,
      exitCode: meta.exitCode,
      durationMs: meta.durationMs,
      estimatedTokens: meta.estimatedTokens,
      omitted: meta.omitted === true,
      command: meta.label || null,
      args: null,
      argsText: null,
      changedFiles: [],
      diffText: null,
      outputText: null,
      needsDetailFetch: false,
    };
  }

  const durationMs = resolveStepDurationMs(item, meta.durationMs);

  switch (item.type) {
    case "command_execution": {
      const lines = toolCallLines({ command: item.input });
      const exitCode = item.exitCode ?? meta.exitCode;
      const failed =
        item.status === "failed" ||
        (exitCode !== null && exitCode !== 0) ||
        item.outputIndicatesFailure === true;
      const needsDetailFetch = turnItemNeedsDetailFetch(item);
      return {
        status: item.status,
        failed,
        exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(item.input, item.output, meta.estimatedTokens),
        omitted: needsDetailFetch || item.outputOmitted === true,
        command: lines.command ?? (meta.label || null),
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch,
      };
    }
    case "dynamic_tool": {
      const unwrapped = unwrapDynamicToolFields(item.toolName, item.input, item.title);
      const lines = toolCallLines({ toolName: unwrapped.toolName, args: unwrapped.input });
      const rawExit: unknown =
        item.output && typeof item.output === "object"
          ? (Reflect.get(item.output, "exitCode") ?? Reflect.get(item.output, "exit_code"))
          : null;
      const exitCode =
        typeof rawExit === "number" && Number.isInteger(rawExit) ? rawExit : meta.exitCode;
      const failed = item.status === "failed" || (exitCode !== null && exitCode !== 0);
      const needsDetailFetch = turnItemNeedsDetailFetch(item);
      return {
        status: item.status,
        failed,
        exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(item.input, item.output, meta.estimatedTokens),
        omitted: needsDetailFetch || item.outputOmitted === true,
        command: lines.command,
        args: lines.args,
        argsText: lines.argsText,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch,
      };
    }
    case "file_change":
      return {
        status: item.status,
        failed: item.status === "failed",
        exitCode: meta.exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(
          item.diffStr ?? item.newStr,
          null,
          meta.estimatedTokens,
        ),
        omitted: false,
        command: null,
        args: null,
        argsText: null,
        changedFiles: resolveFileChanges(item),
        diffText: item.diffStr?.trim() ? item.diffStr : item.newStr?.trim() ? item.newStr : null,
        outputText: null,
        needsDetailFetch: false,
      };
    case "file_search":
      return {
        status: item.status,
        failed: item.status === "failed",
        exitCode: meta.exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(item.pattern, item.results, meta.estimatedTokens),
        omitted: false,
        command: item.pattern?.trim() || null,
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch: false,
      };
    case "web_search":
      return {
        status: item.status,
        failed: item.status === "failed",
        exitCode: meta.exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(item.patterns, item.results, meta.estimatedTokens),
        omitted: false,
        command: item.patterns?.filter(Boolean).join("\n") || null,
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch: false,
      };
    case "subagent":
      return {
        status: item.status,
        failed: item.status === "failed",
        exitCode: meta.exitCode,
        durationMs,
        estimatedTokens: estimateStepTokens(item.prompt, item.result, meta.estimatedTokens),
        omitted: item.resultOmitted === true,
        command: item.prompt?.trim() || null,
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: item.title?.trim() || null,
        needsDetailFetch: false,
      };
    default:
      return {
        status: item.status,
        failed: item.status === "failed",
        exitCode: meta.exitCode,
        durationMs,
        estimatedTokens: meta.estimatedTokens,
        omitted: meta.omitted === true,
        command: meta.label || null,
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: null,
        needsDetailFetch: false,
      };
  }
}
