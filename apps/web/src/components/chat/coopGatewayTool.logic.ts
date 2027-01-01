import { resolveCoopMcpToolPresentation } from "@coop-code/shared/coopMcpToolPresentation";
import {
  COOP_TOOL_CALL_NAME,
  COOP_TOOL_HELP_NAME,
  unwrapCoopGatewayToolCall,
} from "@coop-code/shared/mcpToolPrewarm";
import type { WorkLogEntry } from "../../session-logic";

function asRecord(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

export function isGatewayPlaceholderTitle(
  title: string | null | undefined,
  rawToolName?: string | null | undefined,
): boolean {
  if (title == null) return true;
  const trimmed = title.trim();
  if (trimmed.length === 0) return true;
  const lower = trimmed.toLowerCase();
  if (lower.includes(COOP_TOOL_CALL_NAME) || lower === "run a co-op code tool") return true;
  return rawToolName != null && trimmed === rawToolName.trim();
}

export function unwrapDynamicToolFields(
  toolName: string | null | undefined,
  input: unknown,
  title?: string | null | undefined,
) {
  const unwrapped = unwrapCoopGatewayToolCall(toolName ?? title, input);
  if (unwrapped?.isHelp) {
    return {
      toolName: COOP_TOOL_HELP_NAME,
      input: unwrapped.args ?? input,
      title: title ?? null,
      isHelp: true,
      isUnwrappedCall: false,
    };
  }
  if (unwrapped && unwrapped.tool !== COOP_TOOL_CALL_NAME) {
    const targetTool = unwrapped.tool.trim();
    if (targetTool.length > 0) {
      const presentation = resolveCoopMcpToolPresentation(targetTool, unwrapped.args);
      const nextTitle = isGatewayPlaceholderTitle(title, toolName)
        ? (presentation?.displayName ?? null)
        : (title ?? null);
      return {
        toolName: targetTool,
        input: unwrapped.args ?? input,
        title: nextTitle,
        isHelp: false,
        isUnwrappedCall: true,
      };
    }
  }
  return {
    toolName: toolName ?? null,
    input,
    title: title ?? null,
    isHelp: false,
    isUnwrappedCall: false,
  };
}

const unwrappedWorkEntryCache = new WeakMap<WorkLogEntry, WorkLogEntry>();

function unwrapToolDataRecord(
  toolData: unknown,
  targetTool: string,
  targetArgs: Record<string, unknown> | undefined,
): unknown {
  const record = asRecord(toolData);
  if (!record) return toolData;
  const next: Record<string, unknown> = { ...record };
  if (typeof record.tool === "string") next.tool = targetTool;
  if (typeof record.toolName === "string") next.toolName = targetTool;
  if (targetArgs !== undefined) {
    if ("arguments" in record) next.arguments = targetArgs;
    if ("input" in record) next.input = targetArgs;
    if ("rawInput" in record) next.rawInput = targetArgs;
  }
  return next;
}

export function unwrapCoopGatewayWorkEntry<T extends WorkLogEntry>(entry: T): T {
  const cached = unwrappedWorkEntryCache.get(entry);
  if (cached !== undefined) return cached as T;

  const payload = entry.structuredPayload;
  const projectedItem = entry.projectedItem?.item;
  const data = asRecord(entry.toolData);
  const rawToolName =
    payload?.type === "dynamic_tool" && payload.toolName
      ? payload.toolName
      : projectedItem?.type === "dynamic_tool" && projectedItem.toolName
        ? projectedItem.toolName
        : typeof data?.server === "string" && typeof data.tool === "string"
          ? `${data.server}.${data.tool}`
          : typeof data?.toolName === "string"
            ? data.toolName
            : (entry.toolTitle ?? entry.label);
  const rawInput =
    payload?.type === "dynamic_tool"
      ? payload.input
      : projectedItem?.type === "dynamic_tool"
        ? projectedItem.input
        : (data?.arguments ?? data?.input ?? data?.rawInput);

  const unwrapped = unwrapCoopGatewayToolCall(rawToolName, rawInput);
  if (!unwrapped || unwrapped.isHelp || unwrapped.tool === COOP_TOOL_CALL_NAME) {
    return entry;
  }
  const targetTool = unwrapped.tool.trim();
  if (targetTool.length === 0) return entry;
  const presentation = resolveCoopMcpToolPresentation(targetTool, unwrapped.args);
  const nextStructured =
    payload?.type === "dynamic_tool"
      ? {
          ...payload,
          toolName: targetTool,
          input: unwrapped.args ?? payload.input,
          title: isGatewayPlaceholderTitle(payload.title, payload.toolName)
            ? (presentation?.displayName ?? null)
            : payload.title,
        }
      : payload;
  const nextProjected =
    entry.projectedItem && entry.projectedItem.item.type === "dynamic_tool"
      ? {
          ...entry.projectedItem,
          item: {
            ...entry.projectedItem.item,
            toolName: targetTool,
            input: unwrapped.args ?? entry.projectedItem.item.input,
            title: isGatewayPlaceholderTitle(
              entry.projectedItem.item.title,
              entry.projectedItem.item.toolName,
            )
              ? (presentation?.displayName ?? null)
              : entry.projectedItem.item.title,
          },
        }
      : entry.projectedItem;

  const nextEntry = {
    ...entry,
    label: isGatewayPlaceholderTitle(entry.label, rawToolName)
      ? (presentation?.displayName ?? targetTool)
      : entry.label,
    ...(entry.toolTitle !== undefined
      ? {
          toolTitle: isGatewayPlaceholderTitle(entry.toolTitle, rawToolName)
            ? (presentation?.displayName ?? targetTool)
            : entry.toolTitle,
        }
      : {}),
    ...(entry.toolData !== undefined
      ? { toolData: unwrapToolDataRecord(entry.toolData, targetTool, unwrapped.args) }
      : {}),
    ...(nextStructured !== undefined ? { structuredPayload: nextStructured } : {}),
    ...(nextProjected !== undefined ? { projectedItem: nextProjected } : {}),
  } as T;

  unwrappedWorkEntryCache.set(entry, nextEntry);
  return nextEntry;
}

function extractHelpTargetHint(rawInput: unknown): string | null {
  let record = asRecord(rawInput);
  if (!record && typeof rawInput === "string") {
    const trimmed = rawInput.trim();
    if (trimmed.startsWith("{") && trimmed.endsWith("}")) {
      try {
        record = asRecord(JSON.parse(trimmed));
      } catch {}
    }
  }
  if (!record) return null;
  for (const key of ["tool", "tools", "group", "groups", "category", "query", "search"]) {
    const value = record[key];
    if (typeof value === "string" && value.trim()) return value.trim();
    if (Array.isArray(value)) {
      const items = value
        .filter((item): item is string => typeof item === "string" && item.trim().length > 0)
        .map((item) => item.trim());
      if (items.length > 0) return items.join(", ");
    }
  }
  return null;
}

export function formatCoopToolHelpSummary(title: string | undefined, rawInput: unknown): string {
  const trimmedTitle = title?.trim();
  const isRawHelpName = !trimmedTitle || trimmedTitle.toLowerCase().includes(COOP_TOOL_HELP_NAME);
  const base = isRawHelpName
    ? (resolveCoopMcpToolPresentation(COOP_TOOL_HELP_NAME)?.displayName ??
      "Inspect available Co-op Code tools")
    : trimmedTitle;
  const hint = extractHelpTargetHint(rawInput);
  return hint && !base.includes(hint) ? `${base} · ${hint}` : base;
}
