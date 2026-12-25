import type { EnvironmentId } from "@coop-code/contracts";
import { Atom } from "effect/reactivity";

export const canShareWithGuestAtom = Atom.family((_environmentId: EnvironmentId) =>
  Atom.make(false),
);
