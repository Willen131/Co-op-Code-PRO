import {
  EnvironmentId,
  ProviderInstanceId,
  type EditorId,
  type ServerConfig,
  type ServerProvider,
} from "@coop-code/contracts";
import { DEFAULT_RESOLVED_KEYBINDINGS } from "@coop-code/shared/keybindings";
import { Atom, AtomRegistry } from "effect/reactivity";
import { describe, expect, it, vi } from "vite-plus/test";

import {
  createChatEnvironmentAvailableEditorsAtom,
  createChatEnvironmentKeybindingsAtom,
  createChatProvidersByEnvironmentAtom,
  sameDataIgnoringCheckedAt,
} from "./chatViewConfigAtoms";

const ENV_ID = EnvironmentId.make("env-1");

function makeProvider(overrides: Partial<ServerProvider> = {}): ServerProvider {
  return {
    driver: "codex",
    instanceId: ProviderInstanceId.make("codex"),
    displayName: "Codex",
    enabled: true,
    installed: true,
    version: "1.0.0",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-06-01T00:00:00.000Z",
    models: [],
    skills: [],
    usageLimits: {
      checkedAt: "2026-06-01T00:00:00.000Z",
      windows: [],
    },
    ...overrides,
  } as unknown as ServerProvider;
}

describe("chatViewConfigAtoms", () => {
  it("ignores nested checkedAt changes when comparing provider snapshots", () => {
    const first = makeProvider();
    const refreshed = makeProvider({
      checkedAt: "2026-06-01T00:05:00.000Z",
      usageLimits: {
        checkedAt: "2026-06-01T00:05:00.000Z",
        windows: [],
      } as ServerProvider["usageLimits"],
    });
    const statusChanged = makeProvider({
      checkedAt: "2026-06-01T00:06:00.000Z",
      status: "error",
    });

    expect(sameDataIgnoringCheckedAt(first, refreshed)).toBe(true);
    expect(sameDataIgnoringCheckedAt(first, statusChanged)).toBe(false);
  });

  it("keeps chatProvidersByEnvironmentAtom reference stable across checkedAt-only pushes", () => {
    const source = Atom.make<ReadonlyMap<EnvironmentId, ReadonlyArray<ServerProvider>>>(
      new Map([[ENV_ID, [makeProvider()]]]),
    );
    const derived = createChatProvidersByEnvironmentAtom(source);
    const registry = AtomRegistry.make();
    const notify = vi.fn();
    registry.subscribe(derived, notify);
    const initial = registry.get(derived);

    registry.set(
      source,
      new Map([
        [
          ENV_ID,
          [
            makeProvider({
              checkedAt: "2026-06-01T00:10:00.000Z",
              usageLimits: {
                checkedAt: "2026-06-01T00:10:00.000Z",
                windows: [],
              } as ServerProvider["usageLimits"],
            }),
          ],
        ],
      ]),
    );
    expect(registry.get(derived)).toBe(initial);
    expect(notify).not.toHaveBeenCalled();

    registry.set(
      source,
      new Map([
        [ENV_ID, [makeProvider({ checkedAt: "2026-06-01T00:11:00.000Z", status: "error" })]],
      ]),
    );
    expect(registry.get(derived)).not.toBe(initial);
    expect(notify).toHaveBeenCalledTimes(1);
    registry.dispose();
  });

  it("keeps keybindings and availableEditors atoms stable across unrelated config updates", () => {
    const makeConfig = (
      checkedAt: string,
      availableEditors: ReadonlyArray<EditorId> = ["vscode"],
    ) =>
      ({
        keybindings: DEFAULT_RESOLVED_KEYBINDINGS,
        availableEditors,
        providers: [makeProvider({ checkedAt })],
      }) as unknown as ServerConfig;

    const configAtom = Atom.make<ServerConfig | null>(makeConfig("2026-06-01T00:00:00.000Z"));
    const keybindingsAtom = createChatEnvironmentKeybindingsAtom(() => configAtom)(ENV_ID);
    const editorsAtom = createChatEnvironmentAvailableEditorsAtom(() => configAtom)(ENV_ID);
    const registry = AtomRegistry.make();
    const notifyKeys = vi.fn();
    const notifyEditors = vi.fn();
    registry.subscribe(keybindingsAtom, notifyKeys);
    registry.subscribe(editorsAtom, notifyEditors);
    const initialKeys = registry.get(keybindingsAtom);
    const initialEditors = registry.get(editorsAtom);

    registry.set(configAtom, makeConfig("2026-06-01T00:05:00.000Z", ["vscode"]));
    expect(registry.get(keybindingsAtom)).toBe(initialKeys);
    expect(registry.get(editorsAtom)).toBe(initialEditors);
    expect(notifyKeys).not.toHaveBeenCalled();
    expect(notifyEditors).not.toHaveBeenCalled();

    registry.set(configAtom, makeConfig("2026-06-01T00:06:00.000Z", ["vscode", "cursor"]));
    expect(registry.get(keybindingsAtom)).toBe(initialKeys);
    expect(registry.get(editorsAtom)).toEqual(["vscode", "cursor"]);
    expect(notifyKeys).not.toHaveBeenCalled();
    expect(notifyEditors).toHaveBeenCalledTimes(1);
    registry.dispose();
  });
});
