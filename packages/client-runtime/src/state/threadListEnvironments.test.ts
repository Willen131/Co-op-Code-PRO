import { EnvironmentId, type ServerConfig, type SnoozePresetSetting } from "@coop-code/contracts";
import { Atom, AtomRegistry } from "effect/reactivity";
import { describe, expect, it } from "vite-plus/test";

import { createThreadListEnvironmentsAtom } from "./threadListEnvironments.ts";

function makeConfig(
  options: {
    readonly providers?: ReadonlyArray<{
      readonly instanceId: string;
      readonly driver: string;
      readonly enabled?: boolean;
      readonly displayName?: string;
      readonly accentColor?: string;
      readonly iconUrl?: string;
      readonly checkedAt?: string;
    }>;
    readonly machine?: "laptop" | "desktop" | "server";
    readonly threadAutoSettleOptOut?: boolean;
    readonly snoozePresets?: ReadonlyArray<SnoozePresetSetting> | undefined;
  } = {},
): ServerConfig {
  return {
    providers: (
      options.providers ?? [{ instanceId: "codex", driver: "codex", displayName: "Codex" }]
    ).map((provider) => ({ enabled: true, ...provider })),
    environment: {
      capabilities:
        options.threadAutoSettleOptOut === undefined
          ? {}
          : { threadAutoSettleOptOut: options.threadAutoSettleOptOut },
      platform: { machine: options.machine ?? "laptop" },
    },
    settings:
      options.snoozePresets === undefined ? {} : { snoozePresets: [...options.snoozePresets] },
  } as unknown as ServerConfig;
}

describe("createThreadListEnvironmentsAtom", () => {
  it("keeps unaffected collections stable across volatile config updates and connections", () => {
    const hostIds = Array.from({ length: 12 }, (_, index) =>
      EnvironmentId.make(`host-${String(index + 1).padStart(2, "0")}`),
    );
    const configFor = (index: number, checkedAt = "2026-01-01T00:00:00.000Z") =>
      makeConfig({
        providers: [
          {
            instanceId: "codex",
            driver: "codex",
            displayName: `Codex ${index + 1}`,
            accentColor: "#3b82f6",
            checkedAt,
          },
        ],
        machine: index % 3 === 0 ? "desktop" : "laptop",
        threadAutoSettleOptOut: index % 2 === 0,
        snoozePresets: [{ kind: "after", minutes: 60 }],
      });

    const configsAtom = Atom.make<ReadonlyMap<EnvironmentId, ServerConfig>>(
      new Map(hostIds.map((id, index) => [id, configFor(index)])),
    );
    const connectedAtom = Atom.make<ReadonlyArray<EnvironmentId>>([]);
    const environmentsAtom = createThreadListEnvironmentsAtom(configsAtom, connectedAtom);
    const registry = AtomRegistry.make();
    registry.mount(environmentsAtom);
    try {
      const initial = registry.get(environmentsAtom);
      expect(initial.pinReorderEnvironmentIds.size).toBe(0);
      expect(initial.settlementEnvironmentIds.size).toBe(12);

      let previous = initial;
      for (let index = 0; index < hostIds.length; index += 1) {
        const hostId = hostIds[index]!;
        if (index >= 6) {
          const refreshed = new Map(registry.get(configsAtom));
          refreshed.set(
            hostId,
            configFor(index, `2026-01-01T00:00:${String(index).padStart(2, "0")}.000Z`),
          );
          registry.set(configsAtom, refreshed);
        }
        registry.set(connectedAtom, hostIds.slice(0, index + 1));

        const current = registry.get(environmentsAtom);
        expect(current.providersByEnvironmentId).toBe(initial.providersByEnvironmentId);
        expect(current.machineByEnvironmentId).toBe(initial.machineByEnvironmentId);
        expect(current.settlementEnvironmentIds).toBe(initial.settlementEnvironmentIds);
        expect(current.autoSettleOptOutEnvironmentIds).toBe(initial.autoSettleOptOutEnvironmentIds);
        expect(current.snoozePresetsByEnvironmentId).toBe(initial.snoozePresetsByEnvironmentId);
        expect(current.pinReorderEnvironmentIds).not.toBe(previous.pinReorderEnvironmentIds);
        expect(current.pinReorderEnvironmentIds.has(hostId)).toBe(true);
        previous = current;
      }

      const unknownId = EnvironmentId.make("host-unknown");
      registry.set(connectedAtom, [...hostIds, unknownId]);
      expect(registry.get(environmentsAtom)).toBe(previous);

      const volatileConfigs = new Map(registry.get(configsAtom));
      volatileConfigs.set(hostIds[0]!, configFor(0, "2026-01-01T00:05:00.000Z"));
      registry.set(configsAtom, volatileConfigs);
      expect(registry.get(environmentsAtom)).toBe(previous);
    } finally {
      registry.dispose();
    }
  });

  it("propagates real provider, machine, capability, snooze, and membership changes selectively", () => {
    const hostA = EnvironmentId.make("host-a");
    const hostB = EnvironmentId.make("host-b");
    const hostC = EnvironmentId.make("host-c");
    const configA = makeConfig({
      providers: [{ instanceId: "codex", driver: "codex", displayName: "Work" }],
      machine: "laptop",
      threadAutoSettleOptOut: false,
      snoozePresets: undefined,
    });
    const configB = makeConfig({
      providers: [{ instanceId: "claude", driver: "claudeAgent", displayName: "Personal" }],
      machine: "server",
      threadAutoSettleOptOut: true,
      snoozePresets: [{ kind: "after", minutes: 60 }],
    });

    const configsAtom = Atom.make<ReadonlyMap<EnvironmentId, ServerConfig>>(
      new Map([
        [hostA, configA],
        [hostB, configB],
      ]),
    );
    const connectedAtom = Atom.make<ReadonlyArray<EnvironmentId>>([hostA]);
    const environmentsAtom = createThreadListEnvironmentsAtom(configsAtom, connectedAtom);
    const registry = AtomRegistry.make();
    registry.mount(environmentsAtom);
    try {
      const initial = registry.get(environmentsAtom);

      const configAProviders = makeConfig({
        providers: [
          {
            instanceId: "codex",
            driver: "codex",
            displayName: "Work Renamed",
            accentColor: "#ef4444",
          },
        ],
        machine: "laptop",
        threadAutoSettleOptOut: false,
        snoozePresets: undefined,
      });
      registry.set(
        configsAtom,
        new Map([
          [hostA, configAProviders],
          [hostB, configB],
        ]),
      );
      const afterProvider = registry.get(environmentsAtom);
      expect(afterProvider.providersByEnvironmentId).not.toBe(initial.providersByEnvironmentId);
      expect(afterProvider.providersByEnvironmentId.get(hostB)).toBe(
        initial.providersByEnvironmentId.get(hostB),
      );
      expect(afterProvider.machineByEnvironmentId).toBe(initial.machineByEnvironmentId);
      expect(afterProvider.autoSettleOptOutEnvironmentIds).toBe(
        initial.autoSettleOptOutEnvironmentIds,
      );

      const configAMachine = makeConfig({
        providers: [
          {
            instanceId: "codex",
            driver: "codex",
            displayName: "Work Renamed",
            accentColor: "#ef4444",
          },
        ],
        machine: "desktop",
        threadAutoSettleOptOut: true,
        snoozePresets: [{ kind: "at", day: "tomorrow", time: "09:00" }],
      });
      registry.set(
        configsAtom,
        new Map([
          [hostA, configAMachine],
          [hostB, configB],
        ]),
      );
      const afterFields = registry.get(environmentsAtom);
      expect(afterFields.machineByEnvironmentId.get(hostA)).toBe("desktop");
      expect(afterFields.autoSettleOptOutEnvironmentIds.has(hostA)).toBe(true);
      expect(afterFields.snoozePresetsByEnvironmentId.get(hostA)).toEqual([
        { kind: "at", day: "tomorrow", time: "09:00" },
      ]);
      expect(afterFields.providersByEnvironmentId).toBe(afterProvider.providersByEnvironmentId);

      const configC = makeConfig({ machine: "server", threadAutoSettleOptOut: false });
      registry.set(
        configsAtom,
        new Map([
          [hostA, configAMachine],
          [hostB, configB],
          [hostC, configC],
        ]),
      );
      const afterAdd = registry.get(environmentsAtom);
      expect(afterAdd.settlementEnvironmentIds.has(hostC)).toBe(true);
      expect(afterAdd.pinReorderEnvironmentIds).toBe(afterFields.pinReorderEnvironmentIds);

      registry.set(
        configsAtom,
        new Map([
          [hostB, configB],
          [hostC, configC],
        ]),
      );
      const afterRemove = registry.get(environmentsAtom);
      expect(afterRemove.settlementEnvironmentIds.has(hostA)).toBe(false);
      expect(afterRemove.autoSettleOptOutEnvironmentIds.has(hostA)).toBe(false);
      expect(afterRemove.pinReorderEnvironmentIds.has(hostA)).toBe(false);
      expect(afterRemove.providersByEnvironmentId.has(hostA)).toBe(false);
    } finally {
      registry.dispose();
    }
  });
});
