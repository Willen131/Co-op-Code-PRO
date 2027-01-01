import { describe, expect, it } from "vite-plus/test";

import {
  buildHttpShellResumeQuery,
  buildResumeCursor,
  isEventLogDiverged,
  isKnownShellStreamEventKind,
  normalizeEventLogId,
  reconcileReplaySynchronized,
} from "./eventLogReplay.ts";

describe("eventLogReplay", () => {
  it("normalizes event log ids and detects mismatches", () => {
    expect(normalizeEventLogId(undefined)).toBeUndefined();
    expect(normalizeEventLogId("   ")).toBeUndefined();
    expect(normalizeEventLogId(" log-a ")).toBe("log-a");

    expect(isEventLogDiverged(undefined, "log-a")).toBe(false);
    expect(isEventLogDiverged("log-a", undefined)).toBe(false);
    expect(isEventLogDiverged("log-a", " log-a ")).toBe(false);
    expect(isEventLogDiverged("log-a", "log-b")).toBe(true);
  });

  it("accepts matching or legacy synchronized frames and advances sequence", () => {
    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: undefined,
        syncSequence: undefined,
        syncEventLogId: undefined,
        resumed: true,
        receivedSnapshot: false,
        tainted: false,
      }),
    ).toEqual({ kind: "synchronized", sequence: 10, eventLogId: undefined });

    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: "log-1",
        syncSequence: 14,
        syncEventLogId: "log-1",
        resumed: true,
        receivedSnapshot: false,
        tainted: false,
      }),
    ).toEqual({ kind: "synchronized", sequence: 14, eventLogId: "log-1" });

    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: undefined,
        syncSequence: 10,
        syncEventLogId: "log-1",
        resumed: false,
        receivedSnapshot: true,
        tainted: false,
      }),
    ).toEqual({ kind: "synchronized", sequence: 10, eventLogId: "log-1" });
  });

  it("flags event-log forks, unverified legacy resumes, sequence rollbacks, and tainted caches", () => {
    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: "log-1",
        syncSequence: 10,
        syncEventLogId: "log-2",
        resumed: true,
        receivedSnapshot: false,
        tainted: false,
      }),
    ).toEqual({ kind: "diverged", reason: "event-log-mismatch" });

    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: undefined,
        syncSequence: 10,
        syncEventLogId: "log-1",
        resumed: true,
        receivedSnapshot: false,
        tainted: false,
      }),
    ).toEqual({ kind: "diverged", reason: "unverified-event-log" });

    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: "log-1",
        syncSequence: 9,
        syncEventLogId: "log-1",
        resumed: true,
        receivedSnapshot: false,
        tainted: false,
      }),
    ).toEqual({ kind: "diverged", reason: "sequence-rollback" });

    expect(
      reconcileReplaySynchronized({
        currentSequence: 10,
        currentEventLogId: "log-1",
        syncSequence: 10,
        syncEventLogId: "log-1",
        resumed: true,
        receivedSnapshot: false,
        tainted: true,
      }),
    ).toEqual({ kind: "diverged", reason: "tainted-cache" });
  });

  it("builds resume cursors only when untainted and pairs eventLogId", () => {
    expect(
      buildResumeCursor({ canResume: true, tainted: false, sequence: 7, eventLogId: " log-7 " }),
    ).toEqual({ afterSequence: 7, eventLogId: "log-7" });
    expect(
      buildResumeCursor({ canResume: true, tainted: false, sequence: 7, eventLogId: undefined }),
    ).toEqual({ afterSequence: 7 });
    expect(
      buildResumeCursor({ canResume: true, tainted: true, sequence: 7, eventLogId: "log-7" }),
    ).toBeUndefined();

    expect(
      buildHttpShellResumeQuery({
        canResume: true,
        tainted: false,
        sequence: 9,
        eventLogId: "log-9",
      }),
    ).toEqual({ resumeFrom: 9, eventLogId: "log-9" });
    expect(
      buildHttpShellResumeQuery({
        canResume: false,
        tainted: false,
        sequence: 9,
        eventLogId: "log-9",
      }),
    ).toBeUndefined();

    expect(isKnownShellStreamEventKind("thread.updated")).toBe(true);
    expect(isKnownShellStreamEventKind("future.event")).toBe(false);
  });
});
