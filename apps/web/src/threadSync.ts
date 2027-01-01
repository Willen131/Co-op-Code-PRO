import {
  threadErrorText,
  type EnvironmentThreadStatus,
} from "@coop-code/client-runtime/state/threads";
import { msg } from "gt-react";

import { m, type MessageResolver } from "./i18n/messages";

export type ThreadSyncPhase = "loading" | "syncing";

export function resolveThreadSyncPhase(input: {
  readonly detailExists: boolean;
  readonly shellExists: boolean;
  readonly status: EnvironmentThreadStatus;
  readonly error?: string | null;
}): ThreadSyncPhase | null {
  if (!input.shellExists) {
    return null;
  }
  if (input.error !== undefined && input.error !== null) {
    return null;
  }

  switch (input.status) {
    case "empty":
    case "cached":
    case "synchronizing":
      return input.detailExists ? "syncing" : "loading";
    case "deleted":
    case "live":
      return null;
  }
}

export function resolveThreadSyncError(input: {
  readonly error: string | null;
  readonly environmentUnavailable: boolean;
  readonly status: EnvironmentThreadStatus;
}): string | null {
  if (input.environmentUnavailable || input.status === "deleted" || input.error === null) {
    return null;
  }
  const trimmed = input.error.trim();
  return trimmed.length > 0 ? trimmed : null;
}

export function threadSyncLabel(phase: ThreadSyncPhase, resolve: MessageResolver = m): string {
  return phase === "loading"
    ? resolve(msg("Loading messages..."))
    : resolve(msg("Syncing messages..."));
}

export function threadSyncErrorLabel(error: string, resolve: MessageResolver = m): string {
  return threadErrorText(error, resolve);
}
