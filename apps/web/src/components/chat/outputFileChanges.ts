export interface OutputChange {
  readonly path: string;
  readonly oldPath?: string | undefined;
  readonly operation?: string | undefined;
}

interface DynamicWrite {
  readonly type: "dynamic_tool";
  readonly toolName: string | null;
  readonly title?: string | null | undefined;
  readonly kind?: string | null | undefined;
  readonly input: unknown;
}

export type OutputTool =
  | DynamicWrite
  | {
      readonly type: "file_change";
      readonly fileName: string;
      readonly changes?: readonly OutputChange[] | undefined;
    };

export function unsuccessfulChange(status?: string) {
  return (
    status === "failed" ||
    status === "cancelled" ||
    status === "interrupted" ||
    status === "rolled_back"
  );
}

// Match complete tool names. In particular, TodoWrite, dispatch and edit_plan are not file edits.
const WRITE_NAMES = new Set([
  "write",
  "writefile",
  "writetofile",
  "writetextfile",
  "fswrite",
  "fswritefile",
  "clientwritefile",
  "clientwritetextfile",
  "fswritetextfile",
  "edit",
  "editfile",
  "editfiles",
  "writefiles",
  "multiedit",
  "multieditfile",
  "applyedits",
  "coopdirectedit",
  "notebookedit",
  "fsedit",
  "replace",
  "replacefile",
  "replacefilecontent",
  "multireplacefilecontent",
  "strreplace",
  "strreplaceeditor",
  "strreplacebasededittool",
  "replaceinfile",
  "replaceinfiles",
  "multireplace",
  "multireplacestringinfile",
  "replacestringinfile",
  "create",
  "createfile",
  "appendfile",
  "appendtofile",
  "patch",
  "patchfile",
  "applypatch",
  "applydiff",
  "delete",
  "deletefile",
  "removefile",
  "move",
  "movefile",
  "rename",
  "renamefile",
]);

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function token(value: string) {
  return value.trim().replace(/[_ -]/g, "").toLowerCase();
}

function decodeInput(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    // Partial JSON can arrive while the call is streaming.
    return undefined;
  }
}

const INPUT_KEYS = new Set([
  "input",
  "rawinput",
  "toolinput",
  "toolarguments",
  "args",
  "arguments",
  "params",
  "data",
  "item",
]);

function* inputLayers(value: unknown, depth = 0): Generator<Record<string, unknown>> {
  if (depth > 10) return;
  if (typeof value === "string" && value.trimStart().startsWith("{")) value = decodeInput(value);
  if (!record(value)) return;
  yield value;
  for (const [key, child] of Object.entries(value)) {
    if (INPUT_KEYS.has(token(key))) yield* inputLayers(child, depth + 1);
  }
}

const READ_KIND = /^(?:read|search|execute|grep|glob|find|outline|list|view|inspect|cat|stat)$/i;

function writeName(item: DynamicWrite) {
  let kind = item.kind;
  if (kind && READ_KIND.test(kind)) return null;
  let raw = item.toolName?.trim() || item.title?.trim() || "";
  for (const layer of inputLayers(item.input)) {
    if (typeof layer.kind === "string") {
      if (READ_KIND.test(layer.kind)) return null;
      kind ??= layer.kind;
    }
    if (typeof layer.command === "string" && READ_KIND.test(layer.command.trim())) return null;
    if (/^(?:mcp|mcp_tool_call|call_tool|tools\/call)$/i.test(raw)) {
      const nested = layer.toolName ?? layer.tool ?? layer.name;
      if (typeof nested === "string") raw = nested;
    }
  }
  const mcp = /^mcp__(.+?)__(.+)$/i.exec(raw) ?? /^mcp_([^_]+)_(.+)$/i.exec(raw);
  const name = token(mcp?.[2] ?? raw);
  if (WRITE_NAMES.has(name)) return name;
  if (typeof kind === "string" && /^(edit|write|move|delete)$/i.test(kind)) return token(kind);
  return null;
}

const TARGET_KEYS = new Set([
  "path",
  "file",
  "filename",
  "filepath",
  "targetfile",
  "targetfilepath",
  "filepathabsolute",
  "targetpath",
  "absolutepath",
  "relativepath",
  "relativeworkspacepath",
  "notebookpath",
  "fileuri",
  "uri",
  "newpath",
  "destination",
  "destinationpath",
]);
const NESTED_KEYS = new Set([
  ...INPUT_KEYS,
  "locations",
  "files",
  "paths",
  "filepaths",
  "changes",
  "edits",
  "operations",
  "updates",
  "targets",
  "replacements",
  "replacementchunks",
]);

function patchTargets(patch: string, changes: Map<string, OutputChange>) {
  let previous: string | undefined;
  for (const match of patch.matchAll(
    /^\*\*\* (Add File|Delete File|Update File|Move to): (.+)$/gm,
  )) {
    const path = match[2]!.trim();
    const action = match[1];
    if (action === "Move to" && previous) {
      changes.delete(previous);
      changes.set(path, { path, oldPath: previous, operation: "move" });
    } else {
      changes.set(path, { path, operation: action === "Delete File" ? "delete" : "update" });
    }
    previous = action === "Update File" ? path : undefined;
  }
}

function dynamicTargets(input: unknown, name: string) {
  const changes = new Map<string, OutputChange>();
  const patch = name === "applypatch" || name === "patch" || name === "applydiff";
  const move = /^(move|rename)/.test(name);
  const operation = /^(delete|remove)/.test(name) ? "delete" : undefined;
  function visit(value: unknown, depth: number, key: string) {
    if (depth > 10) return;
    if (typeof value === "string") {
      const text = value.trim();
      if (!text) return;
      if (["paths", "files", "filepaths", "targets"].includes(key)) {
        changes.set(text, { path: text, operation });
      } else if (text.startsWith("{") || text.startsWith("[")) {
        visit(decodeInput(text), depth + 1, key);
      } else if (patch) patchTargets(text, changes);
      return;
    }
    if (Array.isArray(value)) {
      for (const entry of value) visit(entry, depth + 1, key);
      return;
    }
    if (!record(value)) return;
    const rawAction = value.operation ?? value.op;
    const action = typeof rawAction === "string" ? rawAction : operation;
    const moving = move || /^(move|rename)$/i.test(action ?? "");
    // Replacement tools also use from/to for text. Only a move or a standalone target
    // can supply a file destination this way.
    const to = moving || (!value.path && !value.from) ? value.to : undefined;
    const dest =
      value.newPath ?? value.new_path ?? value.destination ?? value.destinationPath ?? to;
    const old =
      value.oldPath ??
      value.old_path ??
      (moving ? (value.source ?? value.from ?? value.path) : undefined);
    for (const [field, child] of Object.entries(value)) {
      const fieldKey = token(field);
      const target = TARGET_KEYS.has(fieldKey) || (fieldKey === "to" && to !== undefined);
      if (target && typeof child === "string" && child.trim()) {
        if (dest && child === old) continue;
        const path = child.trim();
        const oldPath = typeof old === "string" && old !== child ? old : undefined;
        if (!changes.has(path) || oldPath || action)
          changes.set(path, { path, oldPath, operation: action });
      } else if (
        NESTED_KEYS.has(fieldKey) ||
        (patch && ["patch", "patchtext", "diff"].includes(fieldKey))
      ) {
        visit(child, depth + 1, fieldKey);
      }
    }
  }
  visit(input, 0, "input");
  for (const change of changes.values()) {
    if (change.oldPath && change.oldPath !== change.path) changes.delete(change.oldPath);
  }
  return [...changes.values()];
}

// null distinguishes a non-write call from a write with no projected paths.
export function outputFileChanges(item: OutputTool): readonly OutputChange[] | null {
  if (item.type === "dynamic_tool") {
    const name = writeName(item);
    return name ? dynamicTargets(item.input, name) : null;
  }
  const changes = item.changes ?? [];
  if (
    changes.length &&
    (changes.some((change) => change.path === item.fileName || change.oldPath === item.fileName) ||
      /^(patch|files?|changes?)$/i.test(item.fileName))
  )
    return changes;
  return [{ path: item.fileName }, ...changes];
}
