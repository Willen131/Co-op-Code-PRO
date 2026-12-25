import { useAtomValue } from "@effect/atom-react";
import type { DesktopEnvironmentBootstrap } from "@coop-code/contracts";
import { Atom } from "effect/reactivity";

import { acceptDesktopSecondaryBootstraps, readDesktopSecondaryBootstraps } from "./desktopLocal";

const desktopLocalBootstrapsAtom = Atom.make((get) => {
  const bridge = window.desktopBridge;
  let generation = 0;
  const unsubscribe = bridge?.onLocalEnvironmentBootstrapsChanged?.(() => {
    const request = ++generation;
    void bridge.readLocalEnvironmentBootstraps?.().then(
      (entries) => {
        if (generation === request) get.setSelf(acceptDesktopSecondaryBootstraps(entries));
      },
      (error) => console.warn("Could not refresh local environments", error),
    );
  });
  get.addFinalizer(() => {
    ++generation;
    unsubscribe?.();
  });
  return readDesktopSecondaryBootstraps();
}).pipe(Atom.withLabel("desktop-local-bootstraps"));

export function useDesktopLocalBootstraps(): ReadonlyArray<DesktopEnvironmentBootstrap> {
  return useAtomValue(desktopLocalBootstrapsAtom);
}
