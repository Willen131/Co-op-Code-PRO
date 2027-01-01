import type { ProviderManagedSkillRow } from "@coop-code/contracts";
import { msg } from "gt-react";

import type { MessageResolver } from "../../i18n/messages";

export interface SkillUsageFields {
  readonly usageCount?: number | undefined;
  readonly lastUsedAt?: string | null | undefined;
}

export interface SkillUsageSourceRow extends SkillUsageFields {
  readonly name: string;
  readonly path?: string | undefined;
}

export interface FormattedSkillUsage {
  readonly countLabel: string | null;
  readonly lastUsedLabel: string | null;
  readonly combined: string | null;
}

export function normalizeSkillUsageCount(value: unknown): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;
}

export function normalizeSkillLastUsedAt(value: unknown): string | null | undefined {
  if (value === null) return null;
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  if (trimmed.length === 0) return undefined;
  return Number.isFinite(Date.parse(trimmed)) ? trimmed : undefined;
}

export function readOptionalSkillUsage(raw: unknown): SkillUsageFields {
  if (raw === null || typeof raw !== "object" || Array.isArray(raw)) {
    return {};
  }
  const record = raw as { readonly usageCount?: unknown; readonly lastUsedAt?: unknown };
  const usageCount = normalizeSkillUsageCount(record.usageCount);
  const lastUsedAt = normalizeSkillLastUsedAt(record.lastUsedAt);
  return {
    ...(usageCount !== undefined ? { usageCount } : {}),
    ...(lastUsedAt !== undefined ? { lastUsedAt } : {}),
  };
}

function normalizeSkillPathKey(path?: string): string | null {
  if (typeof path !== "string") return null;
  const trimmed = path.trim();
  return trimmed.length > 0 ? trimmed.replaceAll("\\", "/").toLowerCase() : null;
}

function normalizeSkillNameKey(name?: string): string | null {
  if (typeof name !== "string") return null;
  const trimmed = name.trim();
  return trimmed.length > 0 ? trimmed.toLowerCase() : null;
}

export function mergeSkillUsageMetadata<T extends SkillUsageSourceRow>(
  rows: ReadonlyArray<T>,
  usageSources: ReadonlyArray<
    Pick<ProviderManagedSkillRow, "name" | "path" | "usageCount" | "lastUsedAt">
  >,
): T[] {
  if (usageSources.length === 0) {
    return rows.map((row) => ({ ...row, ...readOptionalSkillUsage(row) }));
  }
  const byPath = new Map<string, SkillUsageFields>();
  const byName = new Map<string, SkillUsageFields>();
  for (const source of usageSources) {
    const usage = readOptionalSkillUsage(source);
    if (usage.usageCount === undefined && usage.lastUsedAt === undefined) continue;
    const pathKey = normalizeSkillPathKey(source.path);
    if (pathKey) byPath.set(pathKey, usage);
    const nameKey = normalizeSkillNameKey(source.name);
    if (nameKey && !byName.has(nameKey)) byName.set(nameKey, usage);
  }
  return rows.map((row) => {
    const existing = readOptionalSkillUsage(row);
    const pathKey = normalizeSkillPathKey(row.path);
    const nameKey = normalizeSkillNameKey(row.name);
    const matched =
      (pathKey ? byPath.get(pathKey) : undefined) ?? (nameKey ? byName.get(nameKey) : undefined);
    const usageCount = existing.usageCount ?? matched?.usageCount;
    const lastUsedAt =
      existing.lastUsedAt !== undefined ? existing.lastUsedAt : matched?.lastUsedAt;
    return {
      ...row,
      ...(usageCount !== undefined ? { usageCount } : {}),
      ...(lastUsedAt !== undefined ? { lastUsedAt } : {}),
    };
  });
}

export function formatSkillLastUsedDate(
  lastUsedAt?: string | null,
  includeTime = false,
): string | null {
  const normalized = normalizeSkillLastUsedAt(lastUsedAt);
  if (typeof normalized !== "string") return null;
  const ms = Date.parse(normalized);
  if (!Number.isFinite(ms)) return null;
  const options: Intl.DateTimeFormatOptions = includeTime
    ? { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" }
    : { month: "short", day: "numeric" };
  return new Intl.DateTimeFormat(undefined, options).format(new Date(ms));
}

export function formatSkillUsageSummary(
  input: SkillUsageFields & { readonly includeTime?: boolean | undefined },
  resolve: MessageResolver,
): FormattedSkillUsage {
  const usageCount = normalizeSkillUsageCount(input.usageCount);
  const countLabel =
    usageCount !== undefined
      ? resolve(
          msg("{count, plural, one {{count} use} other {{count} uses}}", {
            count: usageCount,
          }),
        )
      : null;
  const formattedDate = formatSkillLastUsedDate(input.lastUsedAt, input.includeTime);
  const lastUsedLabel =
    formattedDate !== null ? resolve(msg("Last used {time}", { time: formattedDate })) : null;
  const parts = [countLabel, lastUsedLabel].filter((part): part is string => part !== null);
  return {
    countLabel,
    lastUsedLabel,
    combined: parts.length > 0 ? parts.join(" · ") : null,
  };
}
