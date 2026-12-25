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
  readonly jumpTarget: TelemetryJumpTarget;
}

export interface TelemetryStepChangedFile {
  readonly path: string;
  readonly operation?: string | undefined;
}

export interface TelemetryStepDetailView {
  readonly status: string | null;
  readonly exitCode: number | null;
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
      exitCode: meta.exitCode,
      command: meta.label || null,
      args: null,
      argsText: null,
      changedFiles: [],
      diffText: null,
      outputText: null,
      needsDetailFetch: false,
    };
  }

  switch (item.type) {
    case "command_execution": {
      const lines = toolCallLines({ command: item.input });
      return {
        status: item.status,
        exitCode: item.exitCode ?? meta.exitCode,
        command: lines.command ?? (meta.label || null),
        args: null,
        argsText: null,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch: turnItemNeedsDetailFetch(item),
      };
    }
    case "dynamic_tool": {
      const unwrapped = unwrapDynamicToolFields(item.toolName, item.input, item.title);
      const lines = toolCallLines({ toolName: unwrapped.toolName, args: unwrapped.input });
      return {
        status: item.status,
        exitCode: meta.exitCode,
        command: lines.command,
        args: lines.args,
        argsText: lines.argsText,
        changedFiles: [],
        diffText: null,
        outputText: turnItemOutputText(item),
        needsDetailFetch: turnItemNeedsDetailFetch(item),
      };
    }
    case "file_change":
      return {
        status: item.status,
        exitCode: meta.exitCode,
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
        exitCode: meta.exitCode,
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
        exitCode: meta.exitCode,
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
        exitCode: meta.exitCode,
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
        exitCode: meta.exitCode,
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
