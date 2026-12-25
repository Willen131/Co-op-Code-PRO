export type CanonicalPlanToolName =
  | "task_plan"
  | "todowrite"
  | "update_plan"
  | "update_steps"
  | "taskcreate"
  | "taskupdate"
  | "tasklist";

export type PlanStepStatus = "pending" | "in_progress" | "completed" | "failed";

export interface NormalizedPlanStep {
  readonly id: string;
  readonly title: string;
  readonly status: PlanStepStatus;
  readonly detail?: string;
  readonly activeForm?: string;
}

export interface NormalizedPlanPayload {
  readonly tool: CanonicalPlanToolName;
  readonly mode: "replace" | "merge";
  readonly steps: ReadonlyArray<NormalizedPlanStep>;
  readonly explicitInProgress: number;
  readonly hadCancelledOrSkipped?: boolean;
  readonly explanation?: string;
  readonly toolSummary: string;
}

const ACTION_PREFIX_RE = /^(?:(?:run|running|call|calling|execute|executing|invoke|invoking)\s+)+/i;
const COOP_TASK_PLAN_RE = /^(?:(?:mcp_+)?coop[-_]code[:/._-]+)?task_plan$/i;
const MCP_TASK_PLAN_RE = /^mcp_+[a-z0-9._-]+_task_plan$/i;
const BUILTIN_TODO_ALIAS_MAP: Readonly<Record<string, CanonicalPlanToolName>> = {
  todowrite: "todowrite",
  todo_write: "todowrite",
  write_todos: "todowrite",
  update_plan: "update_plan",
  update_steps: "update_steps",
  task_plan: "task_plan",
  taskcreate: "taskcreate",
  task_create: "taskcreate",
  taskupdate: "taskupdate",
  task_update: "taskupdate",
  tasklist: "tasklist",
  task_list: "tasklist",
};

export function stripPlanToolActionPrefix(toolName: string): string {
  return toolName.trim().replace(ACTION_PREFIX_RE, "").trim();
}

export function normalizePlanToolName(
  toolName: string | null | undefined,
): CanonicalPlanToolName | null {
  if (!toolName) return null;
  const stripped = stripPlanToolActionPrefix(toolName).toLowerCase();
  if (!stripped) return null;
  const direct = BUILTIN_TODO_ALIAS_MAP[stripped];
  if (direct) return direct;
  if (COOP_TASK_PLAN_RE.test(stripped) || MCP_TASK_PLAN_RE.test(stripped)) {
    return "task_plan";
  }
  const tail = stripped.split(/[/:.]|__/).at(-1);
  if (tail) {
    const mapped = BUILTIN_TODO_ALIAS_MAP[tail];
    if (mapped) return mapped;
    if (COOP_TASK_PLAN_RE.test(tail) || MCP_TASK_PLAN_RE.test(tail)) {
      return "task_plan";
    }
  }
  if (/^mcp_+[a-z0-9._-]+_(?:todo_?write|write_todos)$/.test(stripped)) {
    return "todowrite";
  }
  return null;
}

export function isPlanManagementToolName(toolName: string | null | undefined): boolean {
  return normalizePlanToolName(toolName) !== null;
}

export function isCoopTaskPlanToolName(toolName: string | null | undefined): boolean {
  return normalizePlanToolName(toolName) === "task_plan";
}

export function isBuiltinTodoToolName(toolName: string | null | undefined): boolean {
  return normalizePlanToolName(toolName) === "todowrite";
}

function readTrimmedString(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

function readStepId(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return String(value);
  return readTrimmedString(value);
}

export function normalizeOptionalPlanStepStatus(raw: unknown): PlanStepStatus | undefined {
  const value = readTrimmedString(raw)?.toLowerCase();
  if (!value) return undefined;
  if (value === "completed" || value === "done" || value === "finished") return "completed";
  if (
    value === "in_progress" ||
    value === "in-progress" ||
    value === "running" ||
    value === "active" ||
    value === "working" ||
    value === "waiting" ||
    value === "preparing" ||
    value === "starting"
  ) {
    return "in_progress";
  }
  if (
    value === "failed" ||
    value === "error" ||
    value === "cancelled" ||
    value === "canceled" ||
    value === "interrupted"
  ) {
    return "failed";
  }
  if (value === "pending" || value === "todo" || value === "queued" || value === "not_started") {
    return "pending";
  }
  return undefined;
}

export function normalizePlanStepStatus(raw: unknown): PlanStepStatus {
  return normalizeOptionalPlanStepStatus(raw) ?? "pending";
}

export function toOrchestrationPlanStepStatus(
  status: PlanStepStatus,
): "pending" | "running" | "completed" | "failed" {
  return status === "in_progress" ? "running" : status;
}

function asPlainObject(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function tryParseJsonObject(raw: string): Record<string, unknown> | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("{")) {
    try {
      return asPlainObject(JSON.parse(trimmed));
    } catch {
      return null;
    }
  }
  const firstBrace = trimmed.indexOf("{");
  const lastBrace = trimmed.lastIndexOf("}");
  if (firstBrace >= 0 && lastBrace > firstBrace) {
    try {
      return asPlainObject(JSON.parse(trimmed.slice(firstBrace, lastBrace + 1)));
    } catch {
      return null;
    }
  }
  return null;
}

function unwrapNestedPlanRecord(
  record: Record<string, unknown>,
  depth = 0,
): Record<string, unknown> {
  if (depth >= 3) return record;
  if (Array.isArray(record.steps) || Array.isArray(record.todos) || Array.isArray(record.plan)) {
    return record;
  }
  for (const key of ["arguments", "args", "params", "input", "rawInput", "payload"]) {
    if (record[key] === undefined) continue;
    const nested = parsePlanRecord(record[key], depth + 1);
    if (nested) return nested;
  }
  return record;
}

export function parsePlanRecord(value: unknown, depth = 0): Record<string, unknown> | null {
  if (depth >= 4 || value === null || value === undefined) return null;
  if (typeof value === "string") {
    const parsed = tryParseJsonObject(value);
    return parsed ? unwrapNestedPlanRecord(parsed, depth + 1) : null;
  }
  if (Array.isArray(value)) {
    for (const entry of value) {
      const item = asPlainObject(entry);
      if (!item) continue;
      if (typeof item.text === "string") {
        const parsed = parsePlanRecord(item.text, depth + 1);
        if (parsed) return parsed;
      }
      const nestedContent = asPlainObject(item.content);
      if (nestedContent && typeof nestedContent.text === "string") {
        const parsed = parsePlanRecord(nestedContent.text, depth + 1);
        if (parsed) return parsed;
      }
    }
    return null;
  }
  const obj = asPlainObject(value);
  if (!obj) return null;
  if (Array.isArray(obj.content)) {
    const fromContent = parsePlanRecord(obj.content, depth + 1);
    if (fromContent) return fromContent;
  }
  return unwrapNestedPlanRecord(obj, depth + 1);
}

export function mergePlanInputPayloads(
  ...sources: ReadonlyArray<unknown>
): Record<string, unknown> | null {
  let merged: Record<string, unknown> | null = null;
  for (const source of sources) {
    const record = parsePlanRecord(source);
    if (!record) continue;
    merged = merged === null ? { ...record } : Object.assign({}, merged, record);
  }
  return merged;
}

function parseStepList(entries: readonly unknown[], titleKeys: readonly string[]) {
  const steps: NormalizedPlanStep[] = [];
  let explicitInProgress = 0;
  let hadCancelledOrSkipped = false;
  for (let idx = 0; idx < entries.length; idx++) {
    const obj = asPlainObject(entries[idx]);
    if (!obj) continue;
    const rawStatus = readTrimmedString(obj.status)?.toLowerCase();
    if (rawStatus === "cancelled" || rawStatus === "canceled" || rawStatus === "skipped") {
      hadCancelledOrSkipped = true;
      continue;
    }
    let title: string | undefined;
    for (const key of titleKeys) {
      title = readTrimmedString(obj[key]);
      if (title) break;
    }
    if (!title) continue;
    const status = normalizePlanStepStatus(rawStatus);
    if (status === "in_progress") explicitInProgress++;
    const detail = readTrimmedString(obj.detail) ?? readTrimmedString(obj.description);
    const activeForm = readTrimmedString(obj.activeForm);
    steps.push({
      id: readStepId(obj.id) ?? String(idx + 1),
      title,
      status,
      ...(detail ? { detail } : {}),
      ...(activeForm ? { activeForm } : {}),
    });
  }
  return { steps, explicitInProgress, ...(hadCancelledOrSkipped ? { hadCancelledOrSkipped } : {}) };
}

export function formatPlanToolSummary(
  steps: ReadonlyArray<NormalizedPlanStep>,
  explicitSummary?: string,
): string {
  const explicit = readTrimmedString(explicitSummary);
  if (explicit) return explicit;
  if (steps.length === 0) return "Task plan";
  const completed = steps.filter((step) => step.status === "completed").length;
  const active = steps.find((step) => step.status === "in_progress");
  if (active) {
    return `${active.activeForm ?? active.title} (${completed}/${steps.length})`;
  }
  if (completed === steps.length) {
    const tail = steps.at(-1)!;
    return `${tail.title} (${completed}/${steps.length})`;
  }
  const next = steps.find((step) => step.status === "pending") ?? steps[0]!;
  return `${next.title} (${completed}/${steps.length})`;
}

export function normalizeAcpPlanEntries(
  entries: ReadonlyArray<unknown>,
): ReadonlyArray<NormalizedPlanStep> {
  return parseStepList(entries, ["content", "title", "text", "step"]).steps;
}

export interface ExtractPlanPayloadInput {
  readonly toolName?: string | null | undefined;
  readonly title?: string | null | undefined;
  readonly input?: unknown;
  readonly rawInput?: unknown;
  readonly output?: unknown;
  readonly content?: unknown;
}

export function extractPlanPayload(input: ExtractPlanPayloadInput): NormalizedPlanPayload | null {
  const tool = normalizePlanToolName(input.toolName) ?? normalizePlanToolName(input.title);
  if (!tool) return null;
  const record = mergePlanInputPayloads(input.rawInput, input.input, input.content, input.output);
  if (!record) return null;
  const explicitSummary =
    readTrimmedString(record.toolSummary) ??
    readTrimmedString(record.summary) ??
    readTrimmedString(record.explanation);
  const explanation = readTrimmedString(record.explanation);

  let listKeys: readonly string[];
  let titleKeys: readonly string[] = ["title", "text", "content", "step"];
  switch (tool) {
    case "task_plan":
      listKeys = ["steps", "todos", "plan"];
      break;
    case "update_steps":
      listKeys = ["steps", "plan", "todos"];
      break;
    case "todowrite":
      listKeys = ["todos", "steps", "plan"];
      titleKeys = ["content", "title", "text", "step"];
      break;
    case "update_plan":
      listKeys = ["plan", "steps"];
      titleKeys = ["step", "title", "text", "content"];
      break;
    default:
      return null;
  }
  const rawEntries = listKeys.map((key) => record[key]).find(Array.isArray);
  if (!rawEntries || (tool === "todowrite" && rawEntries.length === 0)) return null;
  const parsed = parseStepList(rawEntries, titleKeys);
  if (parsed.steps.length === 0 && rawEntries.length > 0 && !parsed.hadCancelledOrSkipped) {
    return null;
  }
  const merge = tool === "task_plan" && readTrimmedString(record.mode)?.toLowerCase() === "merge";
  return {
    tool,
    mode: merge ? "merge" : "replace",
    ...parsed,
    ...(explanation ? { explanation } : {}),
    toolSummary: formatPlanToolSummary(parsed.steps, explicitSummary),
  };
}
