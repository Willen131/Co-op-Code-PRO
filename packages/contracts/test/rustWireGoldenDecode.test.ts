import * as NodeChildProcess from "node:child_process";
import * as NodeCrypto from "node:crypto";
import * as NodeFS from "node:fs";
import * as NodeOS from "node:os";
import * as NodePath from "node:path";
import * as NodeURL from "node:url";
import { beforeAll, describe, expect, it } from "@effect/vitest";
import * as Schema from "effect/Schema";
import {
  OrchestrationV2DomainEventJson,
  OrchestrationV2ThreadProjectionJson,
  OrchestrationV2TurnItemJson,
} from "../src/orchestrationV2.ts";
import { buildWireBinaries } from "./rustWireBinaries.ts";

interface GoldenBundle {
  readonly snapshots: ReadonlyArray<unknown>;
  readonly liveEvents: ReadonlyArray<unknown>;
  readonly poisonedSnapshots: ReadonlyArray<unknown>;
  readonly poisonedLiveEvents: ReadonlyArray<unknown>;
  readonly poisonedDetailItems: ReadonlyArray<unknown>;
}

const decodeThreadProjection = Schema.decodeUnknownSync(OrchestrationV2ThreadProjectionJson);
const decodeDomainEvent = Schema.decodeUnknownSync(OrchestrationV2DomainEventJson);
const decodeTurnItem = Schema.decodeUnknownSync(OrchestrationV2TurnItemJson);

const REPO_ROOT = NodePath.resolve(NodeURL.fileURLToPath(new URL("../../..", import.meta.url)));

let binaries: ReturnType<typeof buildWireBinaries>;

beforeAll(() => {
  const { COOP_WIRE_MATRIX: matrix, COOP_WIRE_RUNTIME: runtime } = process.env;
  // Standalone Vitest runs have no package launcher.
  binaries = matrix && runtime ? { matrix, runtime } : buildWireBinaries();
});

function makeIsolatedTempDir(): string {
  const dir = NodePath.join(NodeOS.tmpdir(), "coop-matrix-qa-ts", NodeCrypto.randomUUID());
  NodeFS.mkdirSync(dir, { recursive: true });
  return dir;
}

function generateRustGoldenBundle(): GoldenBundle {
  const tempDir = makeIsolatedTempDir();
  const outFile = NodePath.join(tempDir, "golden_bundle.json");
  try {
    NodeChildProcess.execFileSync(
      binaries.matrix,
      ["matrix_06_export_golden_wire_bundle", "--exact", "--nocapture"],
      {
        cwd: REPO_ROOT,
        env: { ...process.env, COOP_GOLDEN_OUT: outFile },
        stdio: "pipe",
      },
    );
    const raw = NodeFS.readFileSync(outFile, "utf8");
    return JSON.parse(raw) as GoldenBundle;
  } finally {
    NodeFS.rmSync(tempDir, { recursive: true, force: true });
  }
}

function decodeStrict<A>(label: string, index: number, value: unknown, fn: (u: unknown) => A): A {
  try {
    return fn(value);
  } catch (err) {
    const preview = JSON.stringify(value).slice(0, 600);
    throw new Error(
      `Golden schema decode defect in ${label}[${index}]: ${err instanceof Error ? err.message : String(err)}\nPayload: ${preview}`,
      { cause: err },
    );
  }
}

describe("Rust wire golden decode gate (OrchestrationV2 Effect Schema)", () => {
  it("decodes the external MCP approval emitted by a live Codex session", () => {
    const tempDir = makeIsolatedTempDir();
    const outFile = NodePath.join(tempDir, "approval.json");
    try {
      NodeChildProcess.execFileSync(
        binaries.runtime,
        ["provider_execution::tests::elicitation::codex_mcp_elicitation_session", "--exact"],
        { cwd: REPO_ROOT, env: { ...process.env, COOP_MCP_GOLDEN_OUT: outFile }, stdio: "pipe" },
      );
      const item = decodeTurnItem(JSON.parse(NodeFS.readFileSync(outFile, "utf8")));
      expect(item).toMatchObject({
        type: "approval_request",
        requestKind: "mcp-elicitation",
        providerTurnId: null,
        appName: "Computer Use",
        fullAccessOverride: "provider_check",
        options: [
          { decision: "cancel", label: "Cancel" },
          { decision: "decline", label: "Decline" },
          { decision: "acceptForSession", label: "Always allow this session" },
          { decision: "acceptAlways", label: "Always allow" },
          { decision: "accept", label: "Allow once" },
        ],
      });
    } finally {
      NodeFS.rmSync(tempDir, { recursive: true, force: true });
    }
  });

  it("decodes all 11-driver live snapshots/events and healed legacy 3.86GB poisoned rows with zero defects", () => {
    const bundle = generateRustGoldenBundle();
    expect(bundle.snapshots.length).toBeGreaterThanOrEqual(8);
    expect(bundle.liveEvents.length).toBeGreaterThanOrEqual(20);
    expect(bundle.poisonedSnapshots.length).toBeGreaterThanOrEqual(1);
    expect(bundle.poisonedLiveEvents.length).toBeGreaterThanOrEqual(5);
    expect(bundle.poisonedDetailItems.length).toBeGreaterThanOrEqual(1);

    const decodedSnapshots = bundle.snapshots.map((snap, idx) =>
      decodeStrict("snapshots", idx, snap, decodeThreadProjection),
    );
    const decodedLiveEvents = bundle.liveEvents.map((ev, idx) =>
      decodeStrict("liveEvents", idx, ev, decodeDomainEvent),
    );

    // Verify live matrix coverage: same-thread handoff, recovery handoff, fork/transfer, delegation, errors.
    const totalHandoffs = decodedSnapshots.reduce((n, s) => n + s.contextHandoffs.length, 0);
    const totalTransfers = decodedSnapshots.reduce((n, s) => n + s.contextTransfers.length, 0);
    const totalSubagents = decodedSnapshots.reduce((n, s) => n + s.subagents.length, 0);
    expect(totalHandoffs).toBeGreaterThanOrEqual(3);
    expect(totalTransfers).toBeGreaterThanOrEqual(3);
    expect(totalSubagents).toBeGreaterThanOrEqual(1);

    const errorItems = decodedSnapshots.flatMap((s) =>
      s.turnItems.filter((item) => item.type === "error"),
    );
    expect(errorItems.length).toBeGreaterThanOrEqual(1);
    for (const item of errorItems) {
      expect(item.failure.message.length).toBeLessThanOrEqual(4_096);
      expect(item.failure.message).not.toContain("sk-secret123456");
    }

    const liveTypes = new Set(decodedLiveEvents.map((ev) => ev.type));
    expect(liveTypes.has("context-handoff.updated")).toBe(true);
    expect(liveTypes.has("context-transfer.created")).toBe(true);
    expect(liveTypes.has("turn-item.updated")).toBe(true);
    expect(liveTypes.has("subagent.updated")).toBe(true);
    const refreshedThreads = decodedLiveEvents.flatMap((event) =>
      event.type === "thread.metadata-updated" && event.id.endsWith(":lineage-refresh")
        ? [event.payload.id]
        : [],
    );
    expect(refreshedThreads).toContain("t-golden-handoff");
    expect(refreshedThreads).toContain("t-golden-delegation");

    // Verify simulated legacy 3.86GB poisoned rows heal cleanly on BOTH snapshot and live paths.
    const decodedPoisonedSnaps = bundle.poisonedSnapshots.map((snap, idx) =>
      decodeStrict("poisonedSnapshots", idx, snap, decodeThreadProjection),
    );
    const healedSnap = decodedPoisonedSnaps[0];
    expect(healedSnap).toBeDefined();
    if (!healedSnap) return;

    expect(healedSnap.contextTransfers.length).toBe(2);
    for (const transfer of healedSnap.contextTransfers) {
      expect(["user", "agent", "system"]).toContain(transfer.createdBy);
      expect(transfer.sourcePoint.threadId.length).toBeGreaterThan(0);
      expect(transfer.error).toBeNull();
    }
    expect(healedSnap.contextHandoffs.length).toBe(2);
    for (const handoff of healedSnap.contextHandoffs) {
      expect(handoff.status).toBe("ready");
      expect(handoff.coveredRunOrdinals.from).toBeGreaterThanOrEqual(1);
      expect(handoff.coveredRunOrdinals.to).toBeGreaterThanOrEqual(handoff.coveredRunOrdinals.from);
      expect(handoff.delivery).toBeUndefined();
    }
    const healedHandoffItem = healedSnap.turnItems.find((i) => i.type === "handoff");
    expect(healedHandoffItem).toBeDefined();
    if (healedHandoffItem) {
      expect(healedHandoffItem.contextHandoffId).toBe("ho-poison-1");
    }

    const decodedPoisonedLive = bundle.poisonedLiveEvents.map((ev, idx) =>
      decodeStrict("poisonedLiveEvents", idx, ev, decodeDomainEvent),
    );
    expect(decodedPoisonedLive.length).toBe(5);

    for (const [idx, item] of bundle.poisonedDetailItems.entries()) {
      const decodedItem = decodeStrict("poisonedDetailItems", idx, item, decodeTurnItem);
      expect(decodedItem.type).toBe("handoff");
    }
  });
});
