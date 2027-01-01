import { arrayElementsEqual } from "@coop-code/client-runtime/state/entities";
import { sameData } from "@coop-code/client-runtime/state/same-data";
import type { EditorId, EnvironmentId, ServerConfig, ServerProvider } from "@coop-code/contracts";
import { DEFAULT_RESOLVED_KEYBINDINGS } from "@coop-code/shared/keybindings";
import * as Option from "effect/Option";
import { Atom } from "effect/reactivity";

import { environmentPresentations } from "../../state/presentation";
import { serverEnvironment } from "../../state/server";

const EMPTY_AVAILABLE_EDITORS: ReadonlyArray<EditorId> = Object.freeze([]);

export function sameDataIgnoringCheckedAt(left: unknown, right: unknown): boolean {
  if (Object.is(left, right)) return true;
  if (left === null || right === null || typeof left !== "object" || typeof right !== "object") {
    return false;
  }
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) {
      return false;
    }
    for (let index = 0; index < left.length; index += 1) {
      if (!sameDataIgnoringCheckedAt(left[index], right[index])) return false;
    }
    return true;
  }
  const leftObj = left as Record<string, unknown>;
  const rightObj = right as Record<string, unknown>;
  let leftKeys = 0;
  for (const key in leftObj) {
    if (!Object.hasOwn(leftObj, key) || key === "checkedAt") continue;
    leftKeys += 1;
    if (!Object.hasOwn(rightObj, key) || !sameDataIgnoringCheckedAt(leftObj[key], rightObj[key])) {
      return false;
    }
  }
  let rightKeys = 0;
  for (const key in rightObj) {
    if (Object.hasOwn(rightObj, key) && key !== "checkedAt") rightKeys += 1;
  }
  return leftKeys === rightKeys;
}

export function createChatProvidersByEnvironmentAtom(
  sourceAtom: Atom.Atom<ReadonlyMap<EnvironmentId, ReadonlyArray<ServerProvider>>>,
): Atom.Atom<ReadonlyMap<EnvironmentId, ReadonlyArray<ServerProvider>>> {
  return Atom.make((get) => {
    const source = get(sourceAtom);
    const previous = Option.getOrNull(
      get.self<ReadonlyMap<EnvironmentId, ReadonlyArray<ServerProvider>>>(),
    );
    if (previous === null) return source;
    let changed = previous.size !== source.size;
    const next = new Map<EnvironmentId, ReadonlyArray<ServerProvider>>();
    for (const [environmentId, providers] of source) {
      const prior = previous.get(environmentId);
      if (prior !== undefined && sameDataIgnoringCheckedAt(prior, providers)) {
        next.set(environmentId, prior);
      } else {
        changed = true;
        next.set(environmentId, providers);
      }
    }
    return changed ? next : previous;
  }).pipe(Atom.withLabel("chat-view-providers-by-environment"));
}

export function createChatEnvironmentKeybindingsAtom(
  configValueAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig | null>,
) {
  return Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const next = get(configValueAtom(environmentId))?.keybindings ?? DEFAULT_RESOLVED_KEYBINDINGS;
      const previous = Option.getOrNull(get.self<ServerConfig["keybindings"]>());
      return previous !== null && sameData(previous, next) ? previous : next;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`chat-view-keybindings:${environmentId}`)),
  );
}

export function createChatEnvironmentAvailableEditorsAtom(
  configValueAtom: (environmentId: EnvironmentId) => Atom.Atom<ServerConfig | null>,
) {
  return Atom.family((environmentId: EnvironmentId) =>
    Atom.make((get) => {
      const next = get(configValueAtom(environmentId))?.availableEditors ?? EMPTY_AVAILABLE_EDITORS;
      const previous = Option.getOrNull(get.self<ReadonlyArray<EditorId>>());
      return previous !== null && arrayElementsEqual(previous, next) ? previous : next;
    }).pipe(Atom.setIdleTTL(0), Atom.withLabel(`chat-view-available-editors:${environmentId}`)),
  );
}

export const chatProvidersByEnvironmentAtom = createChatProvidersByEnvironmentAtom(
  environmentPresentations.providersByEnvironmentAtom,
);

export const chatEnvironmentKeybindingsAtom = createChatEnvironmentKeybindingsAtom(
  serverEnvironment.configValueAtom,
);

export const chatEnvironmentAvailableEditorsAtom = createChatEnvironmentAvailableEditorsAtom(
  serverEnvironment.configValueAtom,
);
