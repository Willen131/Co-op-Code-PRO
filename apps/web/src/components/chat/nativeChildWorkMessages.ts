import { msg } from "gt-react";

import type { MessageResolver } from "../../i18n/messages";

export type NativeChildToolFamily = "read" | "search" | "command" | "edit" | "other";

export function formatNativeChildToolGroupSummary(
  resolve: MessageResolver,
  input: {
    readonly family: NativeChildToolFamily;
    readonly uniqueFiles: number;
    readonly calls: number;
    readonly toolName?: string | undefined;
  },
): string {
  const { family, uniqueFiles, calls, toolName } = input;
  switch (family) {
    case "read":
      if (uniqueFiles > 0 && calls > uniqueFiles) {
        return resolve(
          msg(
            "{files, plural, one {Read # file ({calls} calls)} other {Read # files ({calls} calls)}}",
            { files: uniqueFiles, calls },
          ),
        );
      }
      if (uniqueFiles > 0) {
        return resolve(
          msg("{files, plural, one {Read # file} other {Read # files}}", { files: uniqueFiles }),
        );
      }
      return resolve(msg("{calls, plural, one {Read # item} other {Read # items}}", { calls }));
    case "search":
      return resolve(
        msg("{calls, plural, one {Searched # time} other {Searched # times}}", { calls }),
      );
    case "command":
      return resolve(msg("{calls, plural, one {Ran # command} other {Ran # commands}}", { calls }));
    case "edit":
      if (uniqueFiles > 0 && calls > uniqueFiles) {
        return resolve(
          msg(
            "{files, plural, one {Edited # file ({calls} calls)} other {Edited # files ({calls} calls)}}",
            { files: uniqueFiles, calls },
          ),
        );
      }
      if (uniqueFiles > 0) {
        return resolve(
          msg("{files, plural, one {Edited # file} other {Edited # files}}", {
            files: uniqueFiles,
          }),
        );
      }
      return resolve(msg("{calls, plural, one {Edited # item} other {Edited # items}}", { calls }));
    case "other":
      if (toolName) {
        return resolve(
          msg("{tool} ({calls, plural, one {# call} other {# calls}})", {
            tool: toolName,
            calls,
          }),
        );
      }
      return resolve(
        msg("{calls, plural, one {Ran # tool call} other {Ran # tool calls}}", { calls }),
      );
  }
}

export function formatNativeChildShowAll(resolve: MessageResolver, lines: number): string {
  return resolve(msg("Show all ({lines} lines)", { lines }));
}

export type NativeChildWorkLabelKey =
  | "task"
  | "thought"
  | "thinking"
  | "waitingForOutput"
  | "noResultInterrupted"
  | "unattributedOutput"
  | "error"
  | "systemNote"
  | "outputTruncated"
  | "showLess"
  | "copyOutput"
  | "copied"
  | "arguments"
  | "output"
  | "noOutputRecorded"
  | "noStepsRecorded";

export function nativeChildWorkLabel(
  resolve: MessageResolver,
  key: NativeChildWorkLabelKey,
): string {
  switch (key) {
    case "task":
      return resolve(msg("Task"));
    case "thought":
      return resolve(msg("Thought"));
    case "thinking":
      return resolve(msg("Thinking…"));
    case "waitingForOutput":
      return resolve(msg("Waiting for output…"));
    case "noResultInterrupted":
      return resolve(msg("No result recorded / interrupted"));
    case "unattributedOutput":
      return resolve(msg("Unattributed tool output"));
    case "error":
      return resolve(msg("Error"));
    case "systemNote":
      return resolve(msg("System note"));
    case "outputTruncated":
      return resolve(msg("Output truncated"));
    case "showLess":
      return resolve(msg("Show less"));
    case "copyOutput":
      return resolve(msg("Copy output"));
    case "copied":
      return resolve(msg("Copied"));
    case "arguments":
      return resolve(msg("Arguments"));
    case "output":
      return resolve(msg("Output"));
    case "noOutputRecorded":
      return resolve(msg("No output recorded."));
    case "noStepsRecorded":
      return resolve(msg("No steps recorded."));
  }
}
