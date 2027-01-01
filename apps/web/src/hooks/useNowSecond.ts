import { useSyncExternalStore } from "react";
import { visibleSecondTick } from "../lib/visibleClock";

const skipSecondTicks = () => () => {};

export function useNowSecond(enabled = true): number {
  return useSyncExternalStore(
    enabled ? visibleSecondTick.subscribe : skipSecondTicks,
    visibleSecondTick.getSnapshot,
    visibleSecondTick.getSnapshot,
  );
}
